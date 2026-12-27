//! The part of the `reqwest` API this service uses, on top of the Workers
//! `fetch`. The Worker build aliases this crate as `reqwest`.
//!
//! Redirects are never followed, whatever the policy says: the service only
//! talks to fixed endpoints and to signed resolvers, and a redirect would move
//! a request away from the address that was checked.
#![cfg(target_arch = "wasm32")]

pub use bytes::Bytes;
pub use http::{header, StatusCode};
pub use url::Url;

use futures_util::future::{select, Either};
use futures_util::StreamExt;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::pin::pin;
use std::time::Duration;
use worker::send::SendFuture;
use worker::{AbortController, Delay, Fetch, Headers, Method, Request, RequestInit, RequestRedirect};

/// The largest body that is read. Callers apply their own, smaller limits.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Used when neither the client nor the request sets a timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a request failed.
#[derive(Debug, Clone)]
pub enum Error {
    Url(String),
    Timeout,
    Network(String),
    TooLarge,
    Decode(String),
}

impl Error {
    pub fn is_timeout(&self) -> bool {
        matches!(self, Error::Timeout)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Url(message) => write!(formatter, "invalid URL: {message}"),
            Error::Timeout => write!(formatter, "the request timed out"),
            Error::Network(message) => write!(formatter, "the request failed: {message}"),
            Error::TooLarge => write!(formatter, "the response is too large"),
            Error::Decode(message) => write!(formatter, "invalid response: {message}"),
        }
    }
}

impl std::error::Error for Error {}

pub mod redirect {
    /// Kept for the shared code. Redirects are never followed.
    pub struct Policy(());

    impl Policy {
        pub fn none() -> Self {
            Self(())
        }
    }
}

#[derive(Clone, Default)]
pub struct Client {
    timeout: Option<Duration>,
}

#[derive(Default)]
pub struct ClientBuilder(Client);

impl ClientBuilder {
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.0.timeout = Some(timeout);
        self
    }

    pub fn redirect(self, _policy: redirect::Policy) -> Self {
        self
    }

    pub fn build(self) -> Result<Client, Error> {
        Ok(self.0)
    }
}

impl Client {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Get, url.as_ref())
    }

    pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
        self.request(Method::Post, url.as_ref())
    }

    fn request(&self, method: Method, url: &str) -> RequestBuilder {
        RequestBuilder {
            method,
            url: Url::parse(url).map_err(|error| Error::Url(error.to_string())),
            headers: Vec::new(),
            body: Ok(None),
            timeout: self.timeout.unwrap_or(DEFAULT_TIMEOUT),
        }
    }
}

pub struct RequestBuilder {
    method: Method,
    url: Result<Url, Error>,
    headers: Vec<(String, String)>,
    body: Result<Option<String>, Error>,
    timeout: Duration,
}

impl RequestBuilder {
    pub fn header(mut self, name: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        self.headers
            .push((name.as_ref().to_string(), value.as_ref().to_string()));
        self
    }

    pub fn bearer_auth(self, token: impl std::fmt::Display) -> Self {
        self.header("authorization", format!("Bearer {token}"))
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn json<T: Serialize + ?Sized>(mut self, body: &T) -> Self {
        self.body = serde_json::to_string(body)
            .map(Some)
            .map_err(|error| Error::Decode(error.to_string()));
        self.header("content-type", "application/json")
    }

    pub fn form(mut self, fields: &[(&str, &str)]) -> Self {
        let mut encoded = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in fields {
            encoded.append_pair(name, value);
        }
        self.body = Ok(Some(encoded.finish()));
        self.header("content-type", "application/x-www-form-urlencoded")
    }

    /// Sends the request and reads the whole answer inside the timeout.
    pub async fn send(self) -> Result<Response, Error> {
        let timeout = self.timeout;
        SendFuture::new(async move {
            let abort = AbortController::default();
            let signal = abort.signal();
            let outcome = {
                let exchange = pin!(self.exchange(&signal));
                match select(exchange, pin!(Delay::from(timeout))).await {
                    Either::Left((result, _)) => Some(result),
                    Either::Right(_) => None,
                }
            };
            outcome.unwrap_or_else(|| {
                abort.abort();
                Err(Error::Timeout)
            })
        })
        .await
    }

    async fn exchange(self, signal: &worker::AbortSignal) -> Result<Response, Error> {
        let network = |error: worker::Error| Error::Network(error.to_string());
        let url = self.url?;
        let headers = Headers::new();
        for (name, value) in &self.headers {
            headers.append(name, value).map_err(network)?;
        }
        let mut init = RequestInit::new();
        init.with_method(self.method)
            .with_headers(headers)
            .with_redirect(RequestRedirect::Manual);
        if let Some(body) = self.body? {
            init.with_body(Some(body.into()));
        }
        let request = Request::new_with_init(url.as_str(), &init).map_err(network)?;
        let mut answer = Fetch::Request(request)
            .send_with_signal(signal)
            .await
            .map_err(network)?;

        let status = StatusCode::from_u16(answer.status_code())
            .map_err(|error| Error::Decode(error.to_string()))?;
        let mut headers = http::HeaderMap::new();
        for (name, value) in answer.headers().entries() {
            if let (Ok(name), Ok(value)) = (
                http::HeaderName::try_from(name),
                http::HeaderValue::try_from(value),
            ) {
                headers.append(name, value);
            }
        }
        let mut body = Vec::new();
        // A status without a body has no stream to read.
        if let Ok(mut stream) = answer.stream() {
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(network)?;
                if body.len() + chunk.len() > MAX_BODY_BYTES {
                    return Err(Error::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
        }
        Ok(Response {
            status,
            url,
            headers,
            body: Some(body.into()),
        })
    }
}

pub struct Response {
    status: StatusCode,
    url: Url,
    headers: http::HeaderMap,
    body: Option<Bytes>,
}

impl Response {
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn headers(&self) -> &http::HeaderMap {
        &self.headers
    }

    pub fn content_length(&self) -> Option<u64> {
        self.body.as_ref().map(|body| body.len() as u64)
    }

    pub async fn chunk(&mut self) -> Result<Option<Bytes>, Error> {
        Ok(self.body.take().filter(|body| !body.is_empty()))
    }

    pub async fn bytes(self) -> Result<Bytes, Error> {
        Ok(self.body.unwrap_or_default())
    }

    pub async fn text(self) -> Result<String, Error> {
        Ok(String::from_utf8_lossy(&self.body.unwrap_or_default()).into_owned())
    }

    pub async fn json<T: DeserializeOwned>(self) -> Result<T, Error> {
        serde_json::from_slice(&self.body.unwrap_or_default())
            .map_err(|error| Error::Decode(error.to_string()))
    }
}

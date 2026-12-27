//! The address of the other side of a request.
//!
//! axum offers [`ConnectInfo`] only together with its TCP server. A Worker has
//! no socket: the client address comes from the `CF-Connecting-IP` header, and
//! the peer is the unspecified address.

#[cfg(not(target_arch = "wasm32"))]
pub use axum::extract::ConnectInfo;

#[cfg(target_arch = "wasm32")]
pub struct ConnectInfo<T>(pub T);

#[cfg(target_arch = "wasm32")]
#[axum::async_trait]
impl<S: Send + Sync> axum::extract::FromRequestParts<S> for ConnectInfo<std::net::SocketAddr> {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        _parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(std::net::SocketAddr::from(([0, 0, 0, 0], 0))))
    }
}

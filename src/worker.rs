//! The Cloudflare Worker.
//!
//! The Worker sends every API request to one Durable Object, which runs the
//! same axum router as the native server. One object keeps the behaviour of one
//! process: the rate limits, the write locks and the caches of keys, roles and
//! tokens. The data lives in D1.
//!
//! Every other path is a static file of the Worker, served by the runtime.

use crate::credential_vault::{CredentialVault, FileCipher};
use crate::{admin, appkeys, auth, config::store::ConfigStore, credentials, db, devices, legacy};
use crate::{environment, identity, send, AdminLimiters, AppState};
use axum::body::Body;
use http_body_util::BodyExt as _;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OnceCell, RwLock};
use tower::ServiceExt as _;
use worker::{
    console_error, durable_object, event, Context, DurableObject, Env, Request, Response, Result,
    ScheduleContext, ScheduledEvent, State,
};

/// The binding of the D1 database.
const DATABASE: &str = "DB";
/// The binding of the Durable Object namespace.
const SERVICE: &str = "SERVICE";
/// The name of the one object that serves every request.
const INSTANCE: &str = "main";
/// Where the object is created: close to the current users.
const LOCATION: &str = "me";
/// The largest body the object reads. The router applies its own limits.
const MAX_BODY_BYTES: usize = 128 * 1024;

/// Writes one log line to the console of the Worker.
struct ConsoleWriter;

impl std::io::Write for ConsoleWriter {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        worker::console_log!("{}", String::from_utf8_lossy(line).trim_end());
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn service(env: &Env) -> Result<worker::Stub> {
    env.durable_object(SERVICE)?
        .id_from_name(INSTANCE)?
        .get_stub_with_location_hint(LOCATION)
}

#[event(fetch)]
async fn fetch(request: Request, env: Env, _ctx: Context) -> Result<Response> {
    service(&env)?.fetch_with_request(request).await
}

/// Removes the expired dashboard sessions, every hour.
#[event(scheduled)]
async fn scheduled(_event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    let pool = match env.d1(DATABASE) {
        Ok(database) => sqlx::SqlitePool::new(database),
        Err(error) => {
            console_error!("the database is not bound: {error}");
            return;
        }
    };
    if let Err(error) = admin::session::delete_expired(&pool).await {
        console_error!("session cleanup failed: {error}");
    }
}

/// The running service.
#[durable_object]
pub struct FcmService {
    env: Env,
    router: OnceCell<axum::Router>,
}

impl DurableObject for FcmService {
    fn new(_state: State, env: Env) -> Self {
        Self {
            env,
            router: OnceCell::new(),
        }
    }

    async fn fetch(&self, mut request: Request) -> Result<Response> {
        // A failed start is not kept: the next request tries again.
        let router = match self.router.get_or_try_init(|| start(&self.env)).await {
            Ok(router) => router.clone(),
            Err(message) => {
                console_error!("the service could not start: {message}");
                return Response::error("The service is unavailable", 503);
            }
        };

        let mut builder = axum::http::Request::builder()
            .method(request.method().as_ref())
            .uri(request.url()?.as_str());
        for (name, value) in request.headers().entries() {
            builder = builder.header(name, value);
        }
        // A request without a body has no stream to read.
        let body = if request.inner().body().is_some() {
            request.bytes().await?
        } else {
            Vec::new()
        };
        if body.len() > MAX_BODY_BYTES {
            return Response::error("length limit exceeded", 413);
        }
        let request = builder
            .body(Body::from(body))
            .map_err(|error| worker::Error::RustError(error.to_string()))?;

        let response = match router.oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let (parts, body) = response.into_parts();
        let body = body
            .collect()
            .await
            .map_err(|error| worker::Error::RustError(error.to_string()))?
            .to_bytes();

        let headers = worker::Headers::new();
        for (name, value) in &parts.headers {
            if let Ok(value) = value.to_str() {
                headers.append(name.as_str(), value)?;
            }
        }
        let response = if body.is_empty() {
            Response::empty()?
        } else {
            Response::from_bytes(body.to_vec())?
        };
        Ok(response
            .with_status(parts.status.as_u16())
            .with_headers(headers))
    }
}

/// Builds the state and the router, like the start of the native server.
async fn start(env: &Env) -> std::result::Result<axum::Router, String> {
    environment::load(env);
    // The logs of the service go to the logs of the Worker. A Worker has no
    // clock to print, and Cloudflare stamps each line itself. A second start in
    // the same isolate keeps the first subscriber.
    let _ = tracing_subscriber::fmt()
        .with_writer(|| ConsoleWriter)
        .with_ansi(false)
        .without_time()
        .try_init();
    let database = env.d1(DATABASE).map_err(|error| error.to_string())?;
    let pool = sqlx::SqlitePool::new(database);
    let _checked = crate::build_cors_layer()?;

    let service_api_key = crate::env_optional("SERVICE_API_KEY");
    let legacy_api_key = crate::env_optional("API_KEY");
    let legacy_enabled = crate::env_flag("LEGACY_API_KEY_ENABLED");
    let client_ip_header = auth::ClientIpHeader::from_value(Some("cf-connecting-ip"))?;
    let legacy_limit =
        legacy::legacy_limit_from_env(crate::env_optional("LEGACY_RATE_LIMIT_PER_MINUTE").as_deref());

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())?;

    let auth_map: credentials::AuthMap = Arc::new(RwLock::new(HashMap::new()));
    let project_map: credentials::ProjectIdMap = Arc::new(RwLock::new(HashMap::new()));
    let disabled: HashSet<String> = db::list_disabled_apps(&pool)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .collect();
    let cipher = FileCipher::new(
        &crate::env_optional("CREDENTIALS_KEY").ok_or("CREDENTIALS_KEY is not set")?,
    )?;
    let credential_manager = Arc::new(credentials::CredentialManager::new(
        CredentialVault::new(pool.clone(), cipher),
        auth_map.clone(),
        project_map.clone(),
        Arc::new(RwLock::new(disabled)),
        Arc::new(credentials::GoogleVerifier),
        true,
    ));
    credential_manager.load_all().await;

    let config = Arc::new(
        ConfigStore::new(pool.clone())
            .await
            .map_err(|error| error.to_string())?,
    );
    // A campaign that was sending when the object stopped never finished.
    db::fail_stale_sending(&pool)
        .await
        .map_err(|error| error.to_string())?;

    let identity = Arc::new(identity::registry::IdentityRegistry::new(
        config.clone(),
        project_map.clone(),
        client.clone(),
        Arc::new(identity::jwt::SystemEnv),
    ));
    let datasource = Arc::new(crate::datasource::registry::DataSourceRegistry::new(
        config.clone(),
        project_map.clone(),
        auth_map.clone(),
        client.clone(),
        Arc::new(identity::jwt::SystemEnv),
    ));
    let app_keys = Arc::new(appkeys::AppKeyStore::new(pool.clone()));
    let auth_service = auth::AuthService::new(
        project_map.clone(),
        identity.clone(),
        datasource.clone(),
        config.clone(),
        auth::AuthConfig {
            service_api_key,
            legacy_api_key,
            legacy_enabled,
        },
    )
    .with_app_keys(app_keys);
    let tool_auth = admin::ToolAuth::new(pool.clone()).await?;

    let state = Arc::new(AppState {
        db: pool.clone(),
        auth_map: auth_map.clone(),
        project_map,
        client: client.clone(),
        auth: auth_service,
        trust_proxy: true,
        client_ip_header,
        topics_limiter: crate::ratelimit::RateLimiter::new(
            crate::TOPICS_RATE_LIMIT_PER_MINUTE,
            crate::RATE_LIMIT_WINDOW,
        ),
        auth_fail_limiter: crate::ratelimit::RateLimiter::new(
            crate::AUTH_FAILURE_RATE_LIMIT_PER_MINUTE,
            crate::RATE_LIMIT_WINDOW,
        ),
        config,
        tool_auth,
        devices: Arc::new(devices::DeviceStore::new(pool)),
        devices_limiter: crate::ratelimit::RateLimiter::new(
            crate::DEVICES_RATE_LIMIT_PER_MINUTE,
            crate::RATE_LIMIT_WINDOW,
        ),
        identity,
        datasource,
        fcm: Arc::new(send::HttpFcm::new(client, auth_map)),
        role_directory: Arc::new(devices::RoleDirectory::new()),
        template_rate: Arc::new(db::TemplateRateLimiter::new()),
        credentials: credential_manager,
        legacy: Arc::new(legacy::LegacyGuard::new(legacy_limit.limit)),
        admin_limiters: AdminLimiters::new(),
    });

    Ok(crate::build_router(state))
}

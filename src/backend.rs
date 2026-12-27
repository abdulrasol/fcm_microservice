//! Device registrations sent by an app's own backend.
//!
//! The Watt Worker stores the phones of its users and passes every change on,
//! so this service can reach them. It signs in with the application key of the
//! app (or the service key) and names the user. A user token is not accepted
//! here: a user registers only through `/devices/*`.

use crate::devices::{self, Platform};
use crate::peer::ConnectInfo;
use crate::{auth_error_with_limit, config, device_error, ensure_known_app, AppState};
use axum::{
    extract::{rejection::JsonRejection, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;

const MAX_UID_BYTES: usize = 128;

type Answer = Result<Json<Value>, (StatusCode, String)>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Register {
    app: String,
    uid: String,
    token: String,
    platform: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unregister {
    app: String,
    uid: String,
    token: String,
}

/// The desktop platforms of a backend are stored as the closest of the three
/// kinds the service knows.
fn platform(value: &str) -> Result<Platform, (StatusCode, String)> {
    match value {
        "android" => Ok(Platform::Android),
        "ios" | "macos" => Ok(Platform::Ios),
        "web" | "windows" | "linux" => Ok(Platform::Web),
        _ => Err((StatusCode::BAD_REQUEST, "unknown platform".to_string())),
    }
}

/// The checks both routes share: the app, the key, then the fields. The address
/// limits of the user routes do not apply: every call comes from one backend.
async fn check(
    state: &AppState,
    headers: &HeaderMap,
    peer: SocketAddr,
    app: &str,
    uid: &str,
    token: &str,
) -> Result<(), (StatusCode, String)> {
    ensure_known_app(state, app).await?;
    let trusted = state
        .auth
        .trusted_sender(headers, app)
        .await
        .map_err(|error| auth_error_with_limit(state, headers, peer, error))?;
    if trusted.is_none() {
        return Err(auth_error_with_limit(
            state,
            headers,
            peer,
            crate::auth::AuthError::Unauthorized("an application key is required"),
        ));
    }
    if uid.is_empty() || uid.len() > MAX_UID_BYTES || uid.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "the uid is invalid".to_string()));
    }
    devices::validate_token(token).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "the device token is invalid".to_string(),
        )
    })
}

fn invalid_body(_: JsonRejection) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, "invalid request body".to_string())
}

/// `POST /api/v1/backend/devices/register`.
pub async fn register(
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    payload: Result<Json<Register>, JsonRejection>,
) -> Answer {
    let Json(body) = payload.map_err(invalid_body)?;
    check(&state, &headers, peer, &body.app, &body.uid, &body.token).await?;
    let platform = platform(&body.platform)?;
    let max_per_uid = state
        .config
        .get(&body.app)
        .map(|snapshot| snapshot.config.devices.max_per_uid)
        .unwrap_or_else(|| config::Devices::default().max_per_uid);
    let evicted = state
        .devices
        .register(&body.app, &body.uid, &body.token, platform, max_per_uid)
        .await
        .map_err(device_error)?;
    Ok(Json(json!({ "registered": true, "evicted": evicted })))
}

/// `POST /api/v1/backend/devices/unregister`.
pub async fn unregister(
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    payload: Result<Json<Unregister>, JsonRejection>,
) -> Answer {
    let Json(body) = payload.map_err(invalid_body)?;
    check(&state, &headers, peer, &body.app, &body.uid, &body.token).await?;
    let removed = state
        .devices
        .unregister(&body.app, &body.uid, &body.token)
        .await
        .map_err(device_error)?;
    Ok(Json(json!({ "removed": removed })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_platform_of_a_backend_has_a_kind() {
        for (name, kind) in [
            ("android", Platform::Android),
            ("ios", Platform::Ios),
            ("macos", Platform::Ios),
            ("web", Platform::Web),
            ("windows", Platform::Web),
            ("linux", Platform::Web),
        ] {
            assert_eq!(platform(name).ok(), Some(kind), "{name}");
        }
        assert!(platform("watch").is_err());
    }
}

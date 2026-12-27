//! Sign in through a trusted dashboard proxy.
//!
//! The Subultech admin dashboard sits behind Cloudflare Access. Its server side
//! checks the Access token and then calls this API with a shared secret
//! (`ADMIN_PROXY_SECRET`) and the e-mail of the person. Such a request is an
//! owner: whoever Access lets into that dashboard manages every app. Without the
//! secret configured, the two headers mean nothing.

use super::auth::{load_user_by_email, AuthedUser, Role};
use super::{session, AdminError, ToolAuth};
use axum::http::HeaderMap;
use subtle::ConstantTimeEq;

const SECRET_HEADER: &str = "x-admin-proxy-secret";
const ACTOR_HEADER: &str = "x-admin-actor-email";
const MIN_SECRET_BYTES: usize = 32;
/// The stored hash of an account that has no password: it never verifies.
const NO_PASSWORD: &str = "!";

/// Reads the configured secret. A short one is refused rather than accepted.
pub fn configured_secret() -> Option<String> {
    crate::environment::var("ADMIN_PROXY_SECRET")
        .map(|value| value.trim().to_string())
        .filter(|value| value.len() >= MIN_SECRET_BYTES)
}

/// Is this request from the trusted proxy?
pub fn is_trusted(secret: Option<&str>, headers: &HeaderMap) -> bool {
    let (Some(secret), Some(sent)) = (secret, headers.get(SECRET_HEADER)) else {
        return false;
    };
    bool::from(secret.as_bytes().ct_eq(sent.as_bytes()))
}

fn actor(headers: &HeaderMap) -> Option<String> {
    let email = headers.get(ACTOR_HEADER)?.to_str().ok()?;
    crate::cli::normalize_email(email).ok()
}

/// The account of the person behind a trusted request. It is created on the
/// first visit, so the audit log and the test-send device have an owner.
pub async fn authenticate(
    tool_auth: &ToolAuth,
    headers: &HeaderMap,
) -> Result<AuthedUser, AdminError> {
    let email = actor(headers).ok_or_else(AdminError::unauthorized_missing)?;
    let load = |error| AdminError::from_db("load the proxy account", error);

    sqlx::query(
        "INSERT INTO tool_users (email, password_hash, role, must_change_password) \
         VALUES (?, ?, 'owner', 0) ON CONFLICT(email) DO NOTHING",
    )
    .bind(&email)
    .bind(NO_PASSWORD)
    .execute(&tool_auth.pool)
    .await
    .map_err(load)?;

    let user = load_user_by_email(&tool_auth.pool, &email)
        .await
        .map_err(load)?
        .filter(|user| !user.disabled)
        .ok_or_else(AdminError::unauthorized_missing)?;

    Ok(AuthedUser {
        user_id: user.id,
        email: user.email,
        role: Role::Owner,
        apps: user.apps,
        must_change_password: false,
        session_id_hash: String::new(),
        // Access has just checked the person.
        reauth_at: Some(session::now_epoch()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_str(value).expect("a header value"));
        }
        headers
    }

    #[test]
    fn only_the_exact_secret_is_trusted() {
        let good = headers(&[(SECRET_HEADER, SECRET)]);
        assert!(is_trusted(Some(SECRET), &good));
        assert!(!is_trusted(None, &good));
        assert!(!is_trusted(Some(SECRET), &headers(&[])));
        assert!(!is_trusted(
            Some(SECRET),
            &headers(&[(SECRET_HEADER, "0123456789abcdef0123456789abcdeX")])
        ));
    }

    async fn tool_auth() -> std::sync::Arc<ToolAuth> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("the database must open");
        crate::db::migrate(&pool).await.expect("the tables");
        ToolAuth::new(pool).await.expect("the dashboard state")
    }

    #[tokio::test]
    async fn the_first_visit_creates_an_owner_once() {
        let tool_auth = tool_auth().await;
        let visit = headers(&[(ACTOR_HEADER, "Person@Example.com")]);

        let first = authenticate(&tool_auth, &visit).await.expect("signed in");
        let second = authenticate(&tool_auth, &visit).await.expect("signed in");

        assert_eq!(first.role, Role::Owner);
        assert_eq!(first.email, "person@example.com");
        assert_eq!(first.user_id, second.user_id);
        assert!(!crate::admin::password::verify_password(NO_PASSWORD, NO_PASSWORD).await);
    }

    #[tokio::test]
    async fn a_disabled_account_and_a_missing_email_are_refused() {
        let tool_auth = tool_auth().await;
        let visit = headers(&[(ACTOR_HEADER, "person@example.com")]);
        authenticate(&tool_auth, &visit).await.expect("signed in");
        sqlx::query("UPDATE tool_users SET disabled = 1")
            .execute(&tool_auth.pool)
            .await
            .expect("disabled");

        assert!(authenticate(&tool_auth, &visit).await.is_err());
        assert!(authenticate(&tool_auth, &headers(&[])).await.is_err());
    }
}

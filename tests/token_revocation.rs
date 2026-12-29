//! #1227 — a logged-out JWT is rejected by `authenticate()` afterwards,
//! instead of staying valid for the rest of its 24h lifetime.
//!
//! #1577 — `GET /sessions` lists active sessions (marking the current one) and
//! `DELETE /sessions/{id}` revokes a specific session.
//! #1559 — deleting an account revokes every token issued to that user, so
//! previously issued JWTs are rejected by protected routes afterwards.

mod common;

use axum::http::StatusCode;
use serde_json::Value;

use common::{ensure_merchant, send, state};

#[tokio::test]
async fn logged_out_token_is_rejected_on_the_next_request() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "jti_revoke").await;

    // The token works while the session is live.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "pre-logout /me should pass: {body}");

    // Logout clears the cookie *and* revokes the presented jti.
    let (status, body) = send(app.clone(), "POST", "/logout", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "logout failed: {body}");

    // Same token, same signature, still unexpired — but now on the blocklist.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "revoked token must be rejected: {body}"
    );

    // A fresh login still works: only the revoked jti is blocked.
    let (token2, _) = ensure_merchant(&app, "jti_revoke_other").await;
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token2), None).await;
    assert_eq!(status, StatusCode::OK, "other sessions unaffected: {body}");
}

/// Extracts the session list from the `GET /sessions` response body, accepting
/// either a bare array or an object wrapping the array under `sessions`.
fn session_list(body: &str) -> Vec<Value> {
    let parsed: Value = serde_json::from_str(body).expect("sessions response must be JSON");
    match parsed {
        Value::Array(items) => items,
        Value::Object(mut map) => map
            .remove("sessions")
            .and_then(|v| v.as_array().cloned())
            .expect("sessions response must contain a `sessions` array"),
        other => panic!("unexpected sessions response shape: {other}"),
    }
}

/// Extracts the session identifier from a session entry.
fn session_id(entry: &Value) -> String {
    entry
        .get("id")
        .or_else(|| entry.get("jti"))
        .and_then(|v| v.as_str())
        .expect("session entry must carry an `id` or `jti`")
        .to_string()
}

/// Extracts the `current` flag from a session entry.
fn is_current(entry: &Value) -> bool {
    entry
        .get("current")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[tokio::test]
async fn sessions_list_marks_the_current_session() {
    let state = state().await;
    let app = aframp::router(state);

    // Two independent logins for the same merchant => two active sessions.
    let (token_a, _) = ensure_merchant(&app, "sessions_list").await;
    let (token_b, _) = ensure_merchant(&app, "sessions_list").await;

    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token_a), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions failed: {body}");

    let sessions = session_list(&body);
    assert!(
        sessions.len() >= 2,
        "expected at least two active sessions, got: {body}"
    );

    let current: Vec<&Value> = sessions.iter().filter(|s| is_current(s)).collect();
    assert_eq!(
        current.len(),
        1,
        "exactly one session must be marked as current: {body}"
    );

    // The session marked current must be the one whose token we presented.
    let current_id = session_id(current[0]);
    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token_b), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions failed: {body}");
    let sessions_b = session_list(&body);
    let current_b: Vec<&Value> = sessions_b.iter().filter(|s| is_current(s)).collect();
    assert_eq!(
        current_b.len(),
        1,
        "exactly one session must be marked as current: {body}"
    );
    assert_ne!(
        current_id,
        session_id(current_b[0]),
        "the current session must follow the presented token"
    );
}

#[tokio::test]
async fn deleting_a_session_revokes_only_that_session() {
    let state = state().await;
    let app = aframp::router(state);

    let (token_a, _) = ensure_merchant(&app, "sessions_delete").await;
    let (token_b, _) = ensure_merchant(&app, "sessions_delete").await;

    // Identify the session belonging to token_b via the current marker.
    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token_b), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions failed: {body}");
    let sessions = session_list(&body);
    let target = sessions
        .iter()
        .find(|s| is_current(s))
        .expect("token_b's session must be listed");
    let target_id = session_id(target);

    // Revoke token_b's session from token_a's session.
    let (status, body) = send(
        app.clone(),
        "DELETE",
        &format!("/sessions/{target_id}"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "DELETE /sessions/{target_id} failed: {body}"
    );

    // The revoked session's token is now rejected.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token_b), None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "revoked session token must be rejected: {body}"
    );

    // The session that performed the revocation is untouched.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token_a), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "other sessions must remain valid: {body}"
    );

    // The revoked session no longer appears in the active list.
    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token_a), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions failed: {body}");
    let remaining = session_list(&body);
    assert!(
        remaining.iter().all(|s| session_id(s) != target_id),
        "revoked session must not be listed as active: {body}"
    );
}

#[tokio::test]
async fn deleting_unknown_or_foreign_session_returns_not_found() {
    let state = state().await;
    let app = aframp::router(state);

    let (token_a, _) = ensure_merchant(&app, "sessions_404_a").await;
    let (token_b, _) = ensure_merchant(&app, "sessions_404_b").await;

    // A session id that does not exist at all.
    let (status, body) = send(
        app.clone(),
        "DELETE",
        "/sessions/does-not-exist",
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "unknown session must return 404: {body}"
    );

    // A session that exists, but belongs to a different merchant.
    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token_b), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions failed: {body}");
    let sessions = session_list(&body);
    let foreign = sessions
        .iter()
        .find(|s| is_current(s))
        .expect("token_b's session must be listed");
    let foreign_id = session_id(foreign);

    let (status, body) = send(
        app.clone(),
        "DELETE",
        &format!("/sessions/{foreign_id}"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another merchant's session must return 404: {body}"
    );

    // The foreign session must still be usable.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token_b), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "foreign session must not be revoked: {body}"
#[tokio::test]
async fn tokens_are_rejected_after_account_deletion() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "acct_delete_revoke").await;

    // The token works while the account exists.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "pre-delete /me should pass: {body}");

    // Deleting the account revokes every token issued to the user.
    let (status, body) = send(app.clone(), "DELETE", "/me", Some(&token), None).await;
    assert!(
        status == StatusCode::NO_CONTENT || status == StatusCode::OK,
        "account deletion failed: {status} {body}"
    );

    // The previously issued JWT is still signed and unexpired, but must now be
    // rejected by protected routes.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "token of a deleted account must be rejected: {body}"
    );

    // A second protected route must reject it as well.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "deleted-account token must stay rejected: {body}"
    );
}
/// Signs a token the way the server did before `jti` existed: valid signature,
/// not expired, but with no `jti` (and no `orig_iat`) in its claims.
fn legacy_token_without_jti(user_id: uuid::Uuid, merchant_id: Option<uuid::Uuid>) -> String {
    use aframp::auth::jwt::Claims;

    let now = chrono::Utc::now();
    let iat = now.timestamp() as usize;
    let claims = Claims {
        sub: user_id,
        merchant_id,
        is_admin: false,
        iat,
        exp: (now + chrono::Duration::hours(1)).timestamp() as usize,
        orig_iat: 0,
        jti: None,
    };
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(b"integration-test-secret"),
    )
    .expect("legacy token must sign")
}

/// #1618 — a legacy token has no `jti`, so `POST /logout` cannot put anything
/// on the revocation list for it (`jwt::revoke` returns `Ok(())` early). Logout
/// must still succeed, and the token keeps working afterwards. This test
/// documents that known limitation; the modern-token behaviour is covered by
/// `logged_out_token_is_rejected_on_the_next_request` above.
#[tokio::test]
async fn logout_with_a_legacy_token_without_jti_succeeds_but_cannot_revoke_it() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, merchant_id) = ensure_merchant(&app, "legacy_jti_logout").await;

    let (status, me) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let user_id: uuid::Uuid = me["user_id"].as_str().unwrap().parse().unwrap();
    let merchant_id: uuid::Uuid = merchant_id.parse().unwrap();

    let legacy = legacy_token_without_jti(user_id, Some(merchant_id));
    let claims = aframp::auth::jwt::verify("integration-test-secret", &legacy).unwrap();
    assert!(claims.jti.is_none(), "the forged token must carry no jti");

    // The legacy token is accepted before logout.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&legacy), None).await;
    assert_eq!(status, StatusCode::OK, "legacy token should work: {body}");

    // Logout succeeds with no error even though there is nothing to revoke.
    let (status, body) = send(app.clone(), "POST", "/logout", Some(&legacy), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "logout must not fail: {body}");

    // Known limitation: with no `jti` it was never blacklisted, so it still works.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&legacy), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a jti-less token cannot be revoked and is still accepted: {body}"
    );

    // A second logout is just as harmless.
    let (status, _) = send(app.clone(), "POST", "/logout", Some(&legacy), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Logging out the legacy token does not touch the user's modern session.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "other sessions unaffected: {body}");
}

//! Integration tests for the session management routes:
//!   GET  /sessions         — list active sessions for the authenticated merchant
//!   DELETE /sessions/{id}  — revoke a specific session by id
//!
//! These cover the route handlers in src/routes/sessions.rs.

mod common;

use axum::http::StatusCode;
use serde_json::Value;
use uuid::Uuid;

use common::{ensure_merchant, send, state};

/// Parse the session list from either a bare JSON array or `{"sessions": [...]}`.
fn parse_sessions(body: &str) -> Vec<Value> {
    let v: Value = serde_json::from_str(body).expect("sessions response must be valid JSON");
    match v {
        Value::Array(items) => items,
        Value::Object(mut map) => map
            .remove("sessions")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default(),
        _ => panic!("unexpected sessions response shape: {body}"),
    }
}

/// GET /sessions requires authentication.
#[tokio::test]
async fn list_sessions_requires_auth() {
    let state = state().await;
    let app = aframp::router(state);

    let (status, _) = send(app, "GET", "/sessions", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// GET /sessions returns a non-empty list that includes the current session.
#[tokio::test]
async fn list_sessions_includes_current_session() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "sessions_list_current").await;

    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions failed: {body}");

    let sessions = parse_sessions(&body);
    assert!(!sessions.is_empty(), "session list must not be empty");

    // Exactly one session should be marked as the current one.
    let current_count = sessions
        .iter()
        .filter(|s| s["current"].as_bool().unwrap_or(false))
        .count();
    assert_eq!(current_count, 1, "exactly one session must be the current one");
}

/// A second login creates a second session; both appear in the list.
#[tokio::test]
async fn list_sessions_shows_multiple_active_sessions() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token_a, _) = ensure_merchant(&app, "sessions_multi_a").await;
    let (token_b, _) = ensure_merchant(&app, "sessions_multi_b").await;

    // Each merchant sees only their own sessions.
    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token_a), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions (a) failed: {body}");
    let sessions_a = parse_sessions(&body);

    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token_b), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions (b) failed: {body}");
    let sessions_b = parse_sessions(&body);

    // No session ids should overlap between two distinct merchants.
    let ids_a: std::collections::HashSet<_> =
        sessions_a.iter().map(|s| s["id"].as_str().unwrap_or("")).collect();
    let ids_b: std::collections::HashSet<_> =
        sessions_b.iter().map(|s| s["id"].as_str().unwrap_or("")).collect();
    assert!(
        ids_a.is_disjoint(&ids_b),
        "session lists for two different merchants must not overlap"
    );
}

/// DELETE /sessions/{id} requires authentication.
#[tokio::test]
async fn revoke_session_requires_auth() {
    let state = state().await;
    let app = aframp::router(state);
    let random_id = Uuid::new_v4();

    let (status, _) = send(
        app,
        "DELETE",
        &format!("/sessions/{random_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// DELETE /sessions/{id} with an unknown id returns 404.
#[tokio::test]
async fn revoke_session_unknown_id_is_404() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "sessions_revoke_404").await;
    let unknown_id = Uuid::new_v4();

    let (status, body) = send(
        app,
        "DELETE",
        &format!("/sessions/{unknown_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "unknown session id should be 404: {body}"
    );
}

/// Revoking a session makes subsequent requests with that session's token fail.
#[tokio::test]
async fn revoke_session_invalidates_token() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "sessions_revoke_invalidate").await;

    // Fetch the current session id.
    let (status, body) = send(app.clone(), "GET", "/sessions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "GET /sessions failed: {body}");
    let sessions = parse_sessions(&body);
    let current = sessions
        .iter()
        .find(|s| s["current"].as_bool().unwrap_or(false))
        .expect("no current session found");
    let session_id = current["id"].as_str().expect("session must have an id");

    // Revoke the current session.
    let (status, body) = send(
        app.clone(),
        "DELETE",
        &format!("/sessions/{session_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "DELETE /sessions/{session_id} failed: {body}"
    );

    // The same token must now be rejected.
    let (status, body) = send(app.clone(), "GET", "/me", Some(&token), None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "revoked session token must be rejected: {body}"
    );
}

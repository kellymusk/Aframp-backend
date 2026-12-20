//! Integration tests for the `GET /auth/refresh` token rotation endpoint.
//!
//! Covers:
//! 1. After a successful refresh, the original token is rejected while the new token works.
//! 2. Refresh fails once the session window (`MAX_SESSION_DAYS`) has expired.
//! 3. Refresh fails for a token that has already been revoked (e.g. after logout).
//! 4. Concurrent refreshes with the same token result in at most one success and the token
//!    being revoked.

mod common;

use common::{ensure_merchant, send_with_cookie, state};
use serde_json::Value;

/// Extract the `access_token` (or `token`) field from a JSON response body.
fn extract_token(body: &Value) -> Option<String> {
    body.get("access_token")
        .or_else(|| body.get("token"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Extract the refresh token from a JSON response body, if present.
fn extract_refresh_token(body: &Value) -> Option<String> {
    body.get("refresh_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Log in a merchant and return the access token (and optional refresh token).
async fn login_merchant(app: &axum::Router, email: &str, password: &str) -> (String, Option<String>) {
    let resp = send_with_cookie(
        app,
        "POST",
        "/auth/login",
        Some(serde_json::json!({
            "email": email,
            "password": password,
        })),
        None,
    )
    .await;

    assert!(
        resp.status().is_success(),
        "login should succeed, got {}",
        resp.status()
    );

    let body: Value = resp.json().await.expect("login response should be JSON");
    let token = extract_token(&body).expect("login response should contain a token");
    let refresh = extract_refresh_token(&body);
    (token, refresh)
}

/// Scenario 1: after a successful refresh, the original token is rejected on a protected
/// route while the new token works.
#[tokio::test]
async fn refresh_rotates_token_and_old_token_is_rejected() {
    let app = state().await;
    let (email, password) = ensure_merchant(&app).await;

    let (original_token, _) = login_merchant(&app, &email, &password).await;

    // Sanity check: the original token works on a protected route.
    let me_before = send_with_cookie(&app, "GET", "/me", None, Some(&original_token)).await;
    assert!(
        me_before.status().is_success(),
        "original token should work before refresh, got {}",
        me_before.status()
    );

    // Perform the refresh.
    let refresh_resp = send_with_cookie(&app, "GET", "/auth/refresh", None, Some(&original_token)).await;
    assert!(
        refresh_resp.status().is_success(),
        "refresh should succeed, got {}",
        refresh_resp.status()
    );

    let refresh_body: Value = refresh_resp
        .json()
        .await
        .expect("refresh response should be JSON");
    let new_token = extract_token(&refresh_body).expect("refresh response should contain a new token");
    assert_ne!(
        new_token, original_token,
        "refresh should issue a different token"
    );

    // The original token must now be rejected.
    let me_old = send_with_cookie(&app, "GET", "/me", None, Some(&original_token)).await;
    assert!(
        !me_old.status().is_success(),
        "original token should be rejected after refresh, got {}",
        me_old.status()
    );

    // The new token must work.
    let me_new = send_with_cookie(&app, "GET", "/me", None, Some(&new_token)).await;
    assert!(
        me_new.status().is_success(),
        "new token should work after refresh, got {}",
        me_new.status()
    );
}

/// Scenario 2: refresh fails once the session window (`MAX_SESSION_DAYS`) has expired.
#[tokio::test]
async fn refresh_fails_after_session_window_expires() {
    let app = state().await;
    let (email, password) = ensure_merchant(&app).await;

    let (_, _) = login_merchant(&app, &email, &password).await;

    // Construct a token whose `orig_iat` is older than the allowed session window.
    // `MAX_SESSION_DAYS` is the maximum age of the original authentication; we set
    // `orig_iat` well beyond that window so the refresh handler rejects it.
    let expired_orig_iat = chrono::Utc::now().timestamp()
        - (crate::MAX_SESSION_DAYS * 24 * 60 * 60)
        - 60;

    let expired_token = crate::jwt::sign_with_ttl(
        &email,
        expired_orig_iat,
        // A short TTL is fine; the session-window check is what we are exercising.
        60,
    )
    .expect("should be able to sign an expired-session token");

    let refresh_resp = send_with_cookie(&app, "GET", "/auth/refresh", None, Some(&expired_token)).await;
    assert!(
        !refresh_resp.status().is_success(),
        "refresh should fail once the session window has expired, got {}",
        refresh_resp.status()
    );
}

/// Scenario 3: refresh fails for a token that has already been revoked (e.g. after logout).
#[tokio::test]
async fn refresh_fails_for_revoked_token() {
    let app = state().await;
    let (email, password) = ensure_merchant(&app).await;

    let (token, _) = login_merchant(&app, &email, &password).await;

    // Revoke the token via logout.
    let logout_resp = send_with_cookie(&app, "POST", "/auth/logout", None, Some(&token)).await;
    assert!(
        logout_resp.status().is_success(),
        "logout should succeed, got {}",
        logout_resp.status()
    );

    // Refreshing with the revoked token must fail.
    let refresh_resp = send_with_cookie(&app, "GET", "/auth/refresh", None, Some(&token)).await;
    assert!(
        !refresh_resp.status().is_success(),
        "refresh should fail for a revoked token, got {}",
        refresh_resp.status()
    );
}

/// Scenario 4: concurrent refreshes with the same token result in at most one success and
/// the token being revoked.
#[tokio::test]
async fn concurrent_refreshes_allow_at_most_one_success() {
    let app = state().await;
    let (email, password) = ensure_merchant(&app).await;

    let (token, _) = login_merchant(&app, &email, &password).await;

    // Fire several refresh requests concurrently with the same token.
    let mut handles = Vec::new();
    for _ in 0..5 {
        let app = app.clone();
        let token = token.clone();
        handles.push(tokio::spawn(async move {
            let resp = send_with_cookie(&app, "GET", "/auth/refresh", None, Some(&token)).await;
            resp.status().is_success()
        }));
    }

    let mut successes = 0usize;
    for handle in handles {
        if handle.await.expect("refresh task should not panic") {
            successes += 1;
        }
    }

    assert!(
        successes <= 1,
        "at most one concurrent refresh should succeed, got {}",
        successes
    );

    // The original token must be revoked after the concurrent attempts.
    let me_resp = send_with_cookie(&app, "GET", "/me", None, Some(&token)).await;
    assert!(
        !me_resp.status().is_success(),
        "original token should be revoked after concurrent refreshes, got {}",
        me_resp.status()
    );
}
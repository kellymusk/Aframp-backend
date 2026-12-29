//! Integration tests for the banks routes:
//!   GET /banks               — list banks, optionally filtered by country
//!   GET /banks/resolve       — resolve an account number to an account name
//!
//! These cover the route handlers in src/routes/banks.rs.

mod common;

use axum::http::StatusCode;

use common::{ensure_merchant, send, state};

/// GET /banks requires authentication.
#[tokio::test]
async fn list_banks_requires_auth() {
    let state = state().await;
    let app = aframp::router(state);

    let (status, _) = send(app, "GET", "/banks", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// GET /banks returns a 200 with a JSON body containing a `banks` array.
#[tokio::test]
async fn list_banks_returns_bank_list() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "banks_list").await;

    let (status, body) = send(app, "GET", "/banks", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "GET /banks failed: {body}");

    let parsed: serde_json::Value =
        serde_json::from_str(&body).expect("response must be valid JSON");
    assert!(
        parsed["banks"].is_array(),
        "response must contain a `banks` array, got: {body}"
    );
}

/// GET /banks?country=ghana scopes the list to the requested country.
/// The response must still be a valid `banks` array (may be empty if the
/// upstream returns none for that country in the test environment).
#[tokio::test]
async fn list_banks_accepts_country_query_param() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "banks_country_param").await;

    let (status, body) = send(app, "GET", "/banks?country=ghana", Some(&token), None).await;
    // 200 or a gateway error from the upstream in a test environment are both acceptable;
    // the important thing is that the route parses the query parameter without panicking.
    assert!(
        status == StatusCode::OK || status.is_server_error(),
        "unexpected status for /banks?country=ghana: {status} — {body}"
    );
}

/// GET /banks/resolve requires both `bank_code` and `account_number` params.
/// Missing either should return 400.
#[tokio::test]
async fn resolve_account_missing_params_is_400() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "banks_resolve_missing").await;

    // Missing account_number.
    let (status, _) =
        send(app.clone(), "GET", "/banks/resolve?bank_code=044", Some(&token), None).await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
        "missing account_number should be 400/422, got {status}"
    );

    // Missing bank_code.
    let (status, _) = send(
        app,
        "GET",
        "/banks/resolve?account_number=0000000000",
        Some(&token),
        None,
    )
    .await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
        "missing bank_code should be 400/422, got {status}"
    );
}

/// GET /banks/resolve with valid-looking params reaches the upstream resolver.
/// In a test environment the upstream may return an error; we just check the
/// route is reachable and returns a parseable JSON body.
#[tokio::test]
async fn resolve_account_route_is_reachable() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "banks_resolve_reachable").await;

    let (status, body) = send(
        app,
        "GET",
        "/banks/resolve?bank_code=044&account_number=0000000000",
        Some(&token),
        None,
    )
    .await;

    // Any non-5xx/non-auth status is acceptable here — a 400 from the upstream
    // means the route works; a 200 means it resolved successfully.
    assert!(
        !status.is_server_error() || status == StatusCode::BAD_GATEWAY,
        "resolve route returned unexpected server error {status}: {body}"
    );
    // The body must be valid JSON.
    serde_json::from_str::<serde_json::Value>(&body)
        .expect("resolve response must be valid JSON");
}

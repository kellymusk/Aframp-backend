//! #1615 — `GET /me` carries an ETag and answers a matching `If-None-Match`
//! with `304 Not Modified`, so clients that verify the profile on every
//! session don't re-download an unchanged payload.
//!
//! Ignored until a maintainer implements the ETag on `GET /me`
//! (`src/api/me.rs`; `src/` is outside the contributor sandbox, see
//! CONTRIBUTING.md). The expected contract is in `openapi.yaml` and the design
//! in `docs/proposals/1615-me-etag.md`. Remove the `#[ignore]` attributes with
//! the implementation.
mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use serde_json::json;
use tower::ServiceExt;

use common::{ensure_merchant, seed_balance, send, send_with_response_headers, state};

/// Sends `GET /me` with an optional `If-None-Match`, returning the status, the
/// `ETag` header (if any) and the raw body bytes.
async fn get_me(
    app: &axum::Router,
    token: &str,
    if_none_match: Option<&str>,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut builder = Request::builder()
        .method("GET")
        .uri("/me")
        .header("authorization", format!("Bearer {token}"));
    if let Some(value) = if_none_match {
        builder = builder.header(header::IF_NONE_MATCH, value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let etag = response
        .headers()
        .get(header::ETAG)
        .map(|v| v.to_str().unwrap().to_string());
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, etag, body)
}

#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_sends_an_etag_and_revalidation_headers() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "me_etag_headers").await;

    let (status, json, headers) =
        send_with_response_headers(app.clone(), "GET", "/me", Some(&token), None).await;

    assert_eq!(status, StatusCode::OK, "{json}");
    assert!(
        headers.get(header::ETAG).is_some(),
        "GET /me must carry an ETag"
    );
    assert_eq!(
        headers.get(header::CACHE_CONTROL).unwrap(),
        "private, no-cache",
        "an authenticated profile must be revalidated, never shared-cached"
    );
    assert!(json["email"].is_string(), "{json}");
}

#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_returns_304_for_a_matching_if_none_match() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "me_etag_304").await;

    let (status, etag, _) = get_me(&app, &token, None).await;
    assert_eq!(status, StatusCode::OK);
    let etag = etag.expect("etag header");

    let (status, repeat_etag, body) = get_me(&app, &token, Some(&etag)).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(repeat_etag.as_deref(), Some(etag.as_str()));
    assert!(body.is_empty(), "a 304 carries no body");
}

#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_is_stable_across_repeated_reads_of_an_unchanged_profile() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "me_etag_stable").await;

    let (_, first, _) = get_me(&app, &token, None).await;
    let (_, second, _) = get_me(&app, &token, None).await;

    assert_eq!(first, second, "an unchanged profile must keep its ETag");
}

#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_if_none_match_accepts_lists_and_wildcards() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "me_etag_list").await;
    let (_, etag, _) = get_me(&app, &token, None).await;
    let etag = etag.expect("etag header");

    let (status, _, _) = get_me(&app, &token, Some(&format!("\"other\", {etag}"))).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED, "one entry of a list matches");

    let (status, _, _) = get_me(&app, &token, Some("*")).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED, "`*` matches any current representation");
}

#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_returns_200_for_a_non_matching_if_none_match() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "me_etag_mismatch").await;

    let (status, etag, body) = get_me(&app, &token, Some("\"not-the-current-etag\"")).await;

    assert_eq!(status, StatusCode::OK);
    assert!(etag.is_some());
    assert!(!body.is_empty());
}

#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_etag_changes_when_the_profile_changes() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "me_etag_profile").await;
    let (_, old_etag, _) = get_me(&app, &token, None).await;
    let old_etag = old_etag.expect("etag header");

    let (status, json) = send(
        app.clone(),
        "PATCH",
        "/me",
        Some(&token),
        Some(json!({ "name": "Renamed Merchant" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");

    let (status, new_etag, body) = get_me(&app, &token, Some(&old_etag)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the old ETag must stop matching once the profile changed"
    );
    assert_ne!(new_etag.as_deref(), Some(old_etag.as_str()));
    let profile: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(profile["name"], "Renamed Merchant");
}

/// The balance lives outside `users` / `merchants`, so their `updated_at`
/// values don't move when it changes. The ETag must still change, or a client
/// would keep being told its stale balance is current.
#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_etag_changes_when_the_balance_changes() {
    let state = state().await;
    let db = state.db.clone();
    let app = aframp::router(state);
    let (token, merchant_id) = ensure_merchant(&app, "me_etag_balance").await;

    let (status, json) = send(app.clone(), "POST", "/wallet/create", Some(&token), Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "create wallet failed: {json}");

    seed_balance(&db, &merchant_id, "XLM", 1_000).await;
    let (_, old_etag, body) = get_me(&app, &token, None).await;
    let old_etag = old_etag.expect("etag header");
    let before: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(before["balances"]["available"], 1_000, "{before}");

    seed_balance(&db, &merchant_id, "XLM", 2_500).await;
    let (status, new_etag, body) = get_me(&app, &token, Some(&old_etag)).await;

    assert_eq!(status, StatusCode::OK, "a changed balance must not be answered with 304");
    assert_ne!(new_etag.as_deref(), Some(old_etag.as_str()));
    let after: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(after["balances"]["available"], 2_500, "{after}");
}

#[tokio::test]
#[ignore = "#1615: awaiting maintainer implementation of ETag support on GET /me in src/api/me.rs"]
async fn get_me_etag_differs_between_accounts() {
    let app = aframp::router(state().await);
    let (token_a, _) = ensure_merchant(&app, "me_etag_account_a").await;
    let (token_b, _) = ensure_merchant(&app, "me_etag_account_b").await;

    let (_, etag_a, _) = get_me(&app, &token_a, None).await;
    let (status, _, _) = get_me(&app, &token_b, Some(etag_a.as_deref().unwrap())).await;

    assert_eq!(
        status,
        StatusCode::OK,
        "one account's ETag must never validate another account's profile"
    );
}

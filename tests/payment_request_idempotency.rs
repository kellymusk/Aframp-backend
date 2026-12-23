mod common;

use axum::http::StatusCode;
use serde_json::json;

use common::{ensure_merchant, send, send_with_headers, state};

async fn create_wallet(app: &axum::Router, token: &str) {
    let (status, json) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {json}");
}

async fn create_request(
    app: &axum::Router,
    token: &str,
    headers: &[(&str, &str)],
) -> (axum::http::StatusCode, serde_json::Value) {
    send_with_headers(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(token),
        Some(json!({ "amount_stroops": 10_000_000 })),
        headers,
    )
    .await
}

/// #1648: a retry carrying the same `Idempotency-Key` returns the originally
/// created payment request — same id, same memo — instead of minting a second
/// request (and a second QR code) for the same order.
#[tokio::test]
async fn repeated_idempotency_key_returns_the_original_request() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "pr_idem_key").await;
    create_wallet(&app, &token).await;

    let key = uuid::Uuid::new_v4().to_string();
    let (status, original) =
        create_request(&app, &token, &[("Idempotency-Key", &key)]).await;
    assert_eq!(status, StatusCode::OK, "first create failed: {original}");
    assert_eq!(original["merchant_id"], merchant_id);

    let (status, retried) = create_request(&app, &token, &[("Idempotency-Key", &key)]).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "retry with the same key must succeed, not conflict: {retried}"
    );
    assert_eq!(retried["id"], original["id"], "same request is returned");
    assert_eq!(retried["memo"], original["memo"], "no second memo is minted");

    // Exactly one row exists for this order: the retry created nothing.
    let merchant_id: uuid::Uuid = merchant_id.parse().unwrap();
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM payment_requests WHERE merchant_id = $1")
            .bind(merchant_id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(rows, 1, "the retry must not create a second request");

    // A different key is a different order and creates a new request.
    let other_key = uuid::Uuid::new_v4().to_string();
    let (status, other) =
        create_request(&app, &token, &[("Idempotency-Key", &other_key)]).await;
    assert_eq!(status, StatusCode::OK, "create with a fresh key failed: {other}");
    assert_ne!(other["id"], original["id"]);
}

/// Without the header the endpoint keeps its original behaviour: every call
/// creates a new request.
#[tokio::test]
async fn omitted_key_still_creates_distinct_requests() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_idem_absent").await;
    create_wallet(&app, &token).await;

    let (status, first) = create_request(&app, &token, &[]).await;
    assert_eq!(status, StatusCode::OK, "create failed: {first}");
    let (status, second) = create_request(&app, &token, &[]).await;
    assert_eq!(status, StatusCode::OK, "second create failed: {second}");
    assert_ne!(first["id"], second["id"]);
}

/// Keys longer than the withdrawals-style bound are rejected on the header
/// field, mirroring POST /withdrawals.
#[tokio::test]
async fn overlong_idempotency_key_is_rejected() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&app, "pr_idem_long").await;
    create_wallet(&app, &token).await;

    let long = "k".repeat(256);
    let (status, json) = create_request(&app, &token, &[("Idempotency-Key", &long)]).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "overlong key must be rejected: {json}"
    );
    assert_eq!(json["field"], "Idempotency-Key");
}

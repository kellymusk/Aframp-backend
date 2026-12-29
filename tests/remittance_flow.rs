//! Integration tests for the remittance routes:
//!   POST /remittance          — initiate a Stellar remittance
//!   GET  /remittances         — list remittance history
//!   GET  /remittance/estimate — fee estimate for a proposed transfer
//!
//! These cover the route handlers in src/routes/remittance.rs and
//! src/handlers/remittance.rs.

mod common;

use axum::http::StatusCode;
use serde_json::{json, Value};

use common::{ensure_merchant, send, state};

// ---------------------------------------------------------------------------
// POST /remittance
// ---------------------------------------------------------------------------

/// POST /remittance requires authentication.
#[tokio::test]
async fn send_remittance_requires_auth() {
    let state = state().await;
    let app = aframp::router(state);

    let (status, _) = send(
        app,
        "POST",
        "/remittance",
        None,
        Some(json!({
            "destination": "GAAZI4TCR3TY5OJHCTJC2A4QSY6CJWJH5IAJTGKIN2ER7LBNVKOCCWN",
            "amount": "10.00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// POST /remittance with a valid body returns 202 Accepted.
#[tokio::test]
async fn send_remittance_accepted() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "remittance_send").await;

    let (status, body) = send(
        app,
        "POST",
        "/remittance",
        Some(&token),
        Some(json!({
            "destination": "GAAZI4TCR3TY5OJHCTJC2A4QSY6CJWJH5IAJTGKIN2ER7LBNVKOCCWN",
            "amount": "10.00",
            "asset": "XLM"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "POST /remittance failed: {body}");

    let parsed: Value = serde_json::from_str(&body).expect("response must be valid JSON");
    assert!(parsed["id"].is_string(), "response must include an `id`");
    assert_eq!(parsed["status"], "pending", "initial status must be `pending`");
    assert_eq!(parsed["asset"], "XLM");
}

/// POST /remittance with a missing destination returns 400.
#[tokio::test]
async fn send_remittance_missing_destination_is_400() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "remittance_bad_dest").await;

    let (status, _) = send(
        app,
        "POST",
        "/remittance",
        Some(&token),
        Some(json!({ "amount": "10.00" })),
    )
    .await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
        "missing destination should be 400/422, got {status}"
    );
}

/// POST /remittance with a zero or negative amount returns 400.
#[tokio::test]
async fn send_remittance_invalid_amount_is_400() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "remittance_bad_amount").await;

    for amount in &["-5", "0", "not-a-number"] {
        let (status, body) = send(
            app.clone(),
            "POST",
            "/remittance",
            Some(&token),
            Some(json!({
                "destination": "GAAZI4TCR3TY5OJHCTJC2A4QSY6CJWJH5IAJTGKIN2ER7LBNVKOCCWN",
                "amount": amount
            })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "amount={amount} should be rejected with 400, got {status}: {body}"
        );
    }
}

/// POST /remittance defaults the asset to XLM when omitted.
#[tokio::test]
async fn send_remittance_defaults_asset_to_xlm() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "remittance_default_asset").await;

    let (status, body) = send(
        app,
        "POST",
        "/remittance",
        Some(&token),
        Some(json!({
            "destination": "GAAZI4TCR3TY5OJHCTJC2A4QSY6CJWJH5IAJTGKIN2ER7LBNVKOCCWN",
            "amount": "5.00"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "POST /remittance failed: {body}");
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["asset"], "XLM", "asset should default to XLM");
}

// ---------------------------------------------------------------------------
// GET /remittances
// ---------------------------------------------------------------------------

/// GET /remittances requires authentication.
#[tokio::test]
async fn list_remittances_requires_auth() {
    let state = state().await;
    let app = aframp::router(state);

    let (status, _) = send(app, "GET", "/remittances", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// GET /remittances returns 200 with a `remittances` array (may be empty).
#[tokio::test]
async fn list_remittances_returns_array() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "remittances_list").await;

    let (status, body) = send(app, "GET", "/remittances", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "GET /remittances failed: {body}");

    let parsed: Value = serde_json::from_str(&body).expect("response must be valid JSON");
    assert!(
        parsed["remittances"].is_array(),
        "response must contain a `remittances` array: {body}"
    );
}

// ---------------------------------------------------------------------------
// GET /remittance/estimate
// ---------------------------------------------------------------------------

/// GET /remittance/estimate returns a fee breakdown for a valid amount.
#[tokio::test]
async fn remittance_estimate_returns_fee_breakdown() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "remittance_estimate").await;

    let (status, body) = send(
        app,
        "GET",
        "/remittance/estimate?amount=100.00&asset=XLM",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "GET /remittance/estimate failed: {body}"
    );

    let parsed: Value = serde_json::from_str(&body).expect("response must be valid JSON");
    assert!(parsed["amount"].is_string(), "response must include `amount`");
    assert!(parsed["fee"].is_string(), "response must include `fee`");
    assert!(parsed["total"].is_string(), "response must include `total`");
    assert!(parsed["asset"].is_string(), "response must include `asset`");

    // fee + amount == total (floating point equality via string comparison is
    // fragile; just check total is greater than amount).
    let amount: f64 = parsed["amount"].as_str().unwrap().parse().unwrap();
    let total: f64 = parsed["total"].as_str().unwrap().parse().unwrap();
    assert!(total > amount, "total must be greater than amount");
}

/// GET /remittance/estimate with a missing amount returns 400.
#[tokio::test]
async fn remittance_estimate_missing_amount_is_400() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "remittance_estimate_missing").await;

    let (status, _) = send(
        app,
        "GET",
        "/remittance/estimate",
        Some(&token),
        None,
    )
    .await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
        "missing amount should be 400/422, got {status}"
    );
}

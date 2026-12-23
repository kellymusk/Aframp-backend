//! #1125 — GET /balance for merchants with no deposits, after a deposit,
//! and while a confirmation is still pending.

mod common;

use axum::http::StatusCode;
use serde_json::json;

use common::{ensure_merchant, send, state};

#[tokio::test]
async fn new_merchant_with_no_deposits_gets_empty_balance_array() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "bal_empty").await;

    let (status, json) = send(app.clone(), "GET", "/balance", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "expected 200, got {status}: {json}");
    assert_eq!(
        json,
        json!([]),
        "brand-new merchant must get [] — not 404, not an error object"
    );
}

#[tokio::test]
async fn after_one_xlm_deposit_balance_returns_one_entry_with_correct_amounts() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "bal_deposit").await;
    let amount = 25_000_000_i64; // 2.5 XLM in stroops

    // Confirmed deposit: available credited, pending cleared (mirrors the
    // final step of blockchain::worker::process_deposit).
    sqlx::query(
        "INSERT INTO balances (merchant_id, asset, available, pending)
         VALUES ($1::uuid, 'XLM', $2, 0)
         ON CONFLICT (merchant_id, asset)
         DO UPDATE SET available = $2, pending = 0, updated_at = now()",
    )
    .bind(&merchant_id)
    .bind(amount)
    .execute(&state.db)
    .await
    .expect("seed confirmed XLM balance");

    let (status, json) = send(app.clone(), "GET", "/balance", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "balance failed: {json}");
    let rows = json.as_array().expect("GET /balance returns a JSON array");
    assert_eq!(rows.len(), 1, "one deposit asset → one balance row: {json}");
    assert_eq!(rows[0]["asset"], "XLM");
    assert_eq!(rows[0]["available"], amount);
    assert_eq!(rows[0]["pending"], 0);
    assert_eq!(rows[0]["merchant_id"], merchant_id);
}

#[tokio::test]
async fn pending_deposit_shows_pending_gt_zero_and_available_zero() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "bal_pending").await;
    let amount = 10_000_000_i64;

    // Detected but not yet confirmed — the intermediate ledger state before
    // the confirmation-depth threshold moves pending → available.
    sqlx::query(
        "INSERT INTO balances (merchant_id, asset, available, pending)
         VALUES ($1::uuid, 'XLM', 0, $2)
         ON CONFLICT (merchant_id, asset)
         DO UPDATE SET available = 0, pending = $2, updated_at = now()",
    )
    .bind(&merchant_id)
    .bind(amount)
    .execute(&state.db)
    .await
    .expect("seed pending XLM balance");

    let (status, json) = send(app.clone(), "GET", "/balance", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "balance failed: {json}");
    let rows = json.as_array().expect("GET /balance returns a JSON array");
    assert_eq!(rows.len(), 1, "{json}");
    assert_eq!(rows[0]["asset"], "XLM");
    assert_eq!(
        rows[0]["available"], 0,
        "still unconfirmed → available must be 0"
    );
    assert!(
        rows[0]["pending"].as_i64().unwrap() > 0,
        "pending must be > 0 while confirmation is outstanding: {json}"
    );
    assert_eq!(rows[0]["pending"], amount);
}

/// #1596 / #1497 — confirming a deposit stamps `last_deposit_at` on the
/// balance row, `GET /balance` returns it, and a balance row that has never
/// received a deposit reports `null` (present, not missing).
#[tokio::test]
async fn balance_includes_last_deposit_at_after_confirmed_deposit() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "bal_last_deposit").await;
    let merchant_uuid: uuid::Uuid = merchant_id.parse().unwrap();
    let amount = 5_000_000_i64; // 0.5 XLM in stroops

    // A balance row with no deposit yet (e.g. created by a withdrawal refund).
    sqlx::query(
        "INSERT INTO balances (merchant_id, asset, available, pending)
         VALUES ($1, 'cNGN', 0, 0)",
    )
    .bind(merchant_uuid)
    .execute(&state.db)
    .await
    .expect("seed cNGN balance without a deposit");

    let before = chrono::Utc::now() - chrono::Duration::seconds(5);
    aframp::services::balances::credit_confirmed_deposit(&state.db, merchant_uuid, "XLM", amount)
        .await
        .expect("credit confirmed XLM deposit");

    let (status, json) = send(app.clone(), "GET", "/balance", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "balance failed: {json}");
    let rows = json
        .as_array()
        .or_else(|| json["balances"].as_array())
        .expect("GET /balance returns balance rows");

    let xlm = rows
        .iter()
        .find(|r| r["asset"] == "XLM")
        .unwrap_or_else(|| panic!("XLM row present: {json}"));
    assert_eq!(xlm["available"], amount);
    let last_deposit_at: chrono::DateTime<chrono::Utc> = xlm["last_deposit_at"]
        .as_str()
        .unwrap_or_else(|| panic!("last_deposit_at set after a confirmed deposit: {json}"))
        .parse()
        .expect("last_deposit_at is an RFC 3339 timestamp");
    assert!(last_deposit_at >= before, "{json}");

    let cngn = rows
        .iter()
        .find(|r| r["asset"] == "cNGN")
        .unwrap_or_else(|| panic!("cNGN row present: {json}"));
    assert!(
        cngn.get("last_deposit_at").is_some(),
        "last_deposit_at must be present even when null: {json}"
    );
    assert_eq!(
        cngn["last_deposit_at"],
        json!(null),
        "no confirmed deposits → last_deposit_at must be null: {json}"
    );
}

/// #1247 — target behaviour once the balance envelope lands in `src/`: a new
/// merchant gets a zero entry for every supported asset plus the list itself.
/// Ignored until then; see docs/proposals/1247-balance-supported-assets.md.
/// #1503 — `GET /balance` must expose a `supported_assets` field so clients do
/// not hardcode `['XLM', 'cNGN']`. See
/// docs/proposals/1247-balance-supported-assets.md and src/api/balances.rs.
#[tokio::test]
async fn new_merchant_balance_lists_supported_assets() {
    let state = state().await;
    let app = aframp::router(state);
    let (token, _) = ensure_merchant(&app, "bal_supported").await;

    let (status, json) = send(app.clone(), "GET", "/balance", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK, "balance failed: {json}");

    let supported = json["supported_assets"]
        .as_array()
        .unwrap_or_else(|| panic!("supported_assets must be an array: {json}"));
    let assets: Vec<&str> = supported
        .iter()
        .map(|a| a.as_str().expect("supported_assets entries are strings"))
        .collect();
    for expected in ["XLM", "cNGN"] {
        assert!(
            assets.contains(&expected),
            "supported_assets must include {expected}: {json}"
        );
    }

    let rows = json["balances"].as_array().expect("balances array");
    assert_eq!(rows.len(), 2, "one zero entry per supported asset: {json}");
    for (row, asset) in rows.iter().zip(["XLM", "cNGN"]) {
        assert_eq!(row["asset"], asset);
        assert_eq!(row["available"], 0);
        assert_eq!(row["pending"], 0);
    }
}

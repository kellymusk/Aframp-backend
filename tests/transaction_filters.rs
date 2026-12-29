mod common;

use axum::http::StatusCode;
use serde_json::json;

use common::{ensure_merchant, send, state};

async fn app() -> axum::Router {
    aframp::router(state().await)
}

#[tokio::test]
async fn transactions_accept_asset_and_status_filters() {
    let app = app().await;
    let (token, _) = ensure_merchant(&app, "tx_filters").await;

    for path in [
        "/transactions?asset=XLM",
        "/transactions?status=confirmed",
        "/transactions?asset=cNGN&status=detected&limit=10",
    ] {
        let (status, body) = send(app.clone(), "GET", path, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "{path} failed: {body}");
        assert_eq!(body["data"], json!([]), "{path} should be empty: {body}");
        assert!(body["next_cursor"].is_null(), "{path}: {body}");
    }
}

#[tokio::test]
async fn transactions_reject_unknown_status() {
    let app = app().await;
    let (token, _) = ensure_merchant(&app, "tx_filters_bad").await;

    let (status, body) = send(
        app.clone(),
        "GET",
        "/transactions?status=pending",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_PARAMETERS");

    let (status, body) = send(
        app.clone(),
        "GET",
        "/transactions?asset=",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_PARAMETERS");
}

#[tokio::test]
async fn transactions_filters_narrow_the_result_set() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "tx_filters_rows").await;
    let (status, wallet) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {wallet}");

    for (asset, status) in [
        ("XLM", "confirmed"),
        ("XLM", "detected"),
        ("cNGN", "confirmed"),
    ] {
        sqlx::query(
            "INSERT INTO payments
               (merchant_id, wallet_id, wallet_address, tx_hash, amount_stroops, asset, network, status)
             VALUES ($1::uuid, $2::uuid, $3, $4, 1000, $5, 'stellar', $6)",
        )
        .bind(&merchant_id)
        .bind(wallet["id"].as_str().unwrap())
        .bind(wallet["address"].as_str().unwrap())
        .bind(format!("tx_filter_{}", uuid::Uuid::new_v4().simple()))
        .bind(asset)
        .bind(status)
        .execute(&state.db)
        .await
        .unwrap();
    }

    for (path, expected) in [
        ("/transactions", 3),
        ("/transactions?asset=XLM", 2),
        ("/transactions?status=confirmed", 2),
        ("/transactions?asset=XLM&status=detected", 1),
    ] {
        let (status, body) = send(app.clone(), "GET", path, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "{path} failed: {body}");
        assert_eq!(
            body["data"].as_array().unwrap().len(),
            expected,
            "{path}: {body}"
        );
    }
}

#[tokio::test]
async fn transactions_asset_filter_returns_only_matching_asset() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "tx_filters_asset").await;
    let (status, wallet) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {wallet}");

    for (asset, status) in [
        ("XLM", "confirmed"),
        ("XLM", "detected"),
        ("cNGN", "confirmed"),
        ("USDC", "confirmed"),
    ] {
        sqlx::query(
            "INSERT INTO payments
               (merchant_id, wallet_id, wallet_address, tx_hash, amount_stroops, asset, network, status)
             VALUES ($1::uuid, $2::uuid, $3, $4, 1000, $5, 'stellar', $6)",
        )
        .bind(&merchant_id)
        .bind(wallet["id"].as_str().unwrap())
        .bind(wallet["address"].as_str().unwrap())
        .bind(format!("tx_asset_{}", uuid::Uuid::new_v4().simple()))
        .bind(asset)
        .bind(status)
        .execute(&state.db)
        .await
        .unwrap();
    }

    for (path, expected_asset, expected_len) in [
        ("/transactions?asset=XLM", "XLM", 2),
        ("/transactions?asset=cNGN", "cNGN", 1),
        ("/transactions?asset=USDC", "USDC", 1),
        ("/transactions?asset=XLM&status=detected", "XLM", 1),
        ("/transactions?asset=cNGN&status=detected", "cNGN", 0),
    ] {
        let (status, body) = send(app.clone(), "GET", path, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "{path} failed: {body}");
        let data = body["data"].as_array().unwrap();
        assert_eq!(data.len(), expected_len, "{path}: {body}");
        for row in data {
            assert_eq!(
                row["asset"].as_str().unwrap(),
                expected_asset,
                "{path} returned unexpected asset: {body}"
            );
        }
    }

    let (status, body) = send(
        app.clone(),
        "GET",
        "/transactions?asset=",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "INVALID_PARAMETERS", "{body}");
}

#[tokio::test]
async fn transactions_date_range_filter_returns_only_matching_period() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (token, merchant_id) = ensure_merchant(&app, "tx_filters_dates").await;
    let (status, wallet) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {wallet}");

    // (created_at, tx_hash) — two inside March 2025, two outside.
    let rows = [
        ("2025-03-05T10:00:00Z", "tx_date_march_early"),
        ("2025-03-31T23:59:59Z", "tx_date_march_late"),
        ("2025-02-28T23:59:59Z", "tx_date_february"),
        ("2025-04-01T00:00:00Z", "tx_date_april"),
    ];

    for (created_at, tx_hash) in rows {
        sqlx::query(
            "INSERT INTO payments
               (merchant_id, wallet_id, wallet_address, tx_hash, amount_stroops, asset, network, status, created_at)
             VALUES ($1::uuid, $2::uuid, $3, $4, 1000, 'XLM', 'stellar', 'confirmed', $5::timestamptz)",
        )
        .bind(&merchant_id)
        .bind(wallet["id"].as_str().unwrap())
        .bind(wallet["address"].as_str().unwrap())
        .bind(tx_hash)
        .bind(created_at)
        .execute(&state.db)
        .await
        .unwrap();
    }

    let (status, body) = send(
        app.clone(),
        "GET",
        "/transactions?from=2025-03-01&to=2025-03-31",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "date range failed: {body}");
    let data = body["data"].as_array().unwrap();
    assert_eq!(data.len(), 2, "expected only March deposits: {body}");
    let mut hashes: Vec<&str> = data
        .iter()
        .map(|row| row["tx_hash"].as_str().unwrap())
        .collect();
    hashes.sort_unstable();
    assert_eq!(hashes, vec!["tx_date_march_early", "tx_date_march_late"]);
}

#[tokio::test]
async fn transactions_date_range_filter_rejects_invalid_ranges() {
    let app = app().await;
    let (token, _) = ensure_merchant(&app, "tx_filters_dates_bad").await;

    for path in [
        "/transactions?from=not-a-date",
        "/transactions?to=2025-13-01",
        "/transactions?from=2025-03-31&to=2025-03-01",
    ] {
        let (status, body) = send(app.clone(), "GET", path, Some(&token), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body["code"], "INVALID_PARAMETERS", "{path}: {body}");
    }
}

// ---------------------------------------------------------------------------
// #1619 — `from` / `to` on `GET /transactions`: bounds, composition with the
// other filters, and cursor pagination while a range is active. The design is
// in docs/proposals/1619-transactions-range-cursor.md.
// ---------------------------------------------------------------------------

/// A merchant with a wallet and one payment per `(created_at, tx_hash, asset,
/// status)` row, returning the auth token.
async fn merchant_with_payments(
    state: &aframp::AppState,
    app: &axum::Router,
    seed: &str,
    rows: &[(String, String, &str, &str)],
) -> String {
    let (token, merchant_id) = ensure_merchant(app, seed).await;
    let (status, wallet) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {wallet}");

    for (created_at, tx_hash, asset, pay_status) in rows {
        sqlx::query(
            "INSERT INTO payments
               (merchant_id, wallet_id, wallet_address, tx_hash, amount_stroops, asset, network, status, created_at)
             VALUES ($1::uuid, $2::uuid, $3, $4, 1000, $5, 'stellar', $6, $7::timestamptz)",
        )
        .bind(&merchant_id)
        .bind(wallet["id"].as_str().unwrap())
        .bind(wallet["address"].as_str().unwrap())
        // `tx_hash` is globally UNIQUE and the test database persists across
        // runs, so scope each hash to this merchant; `tx_hashes` strips it.
        .bind(format!("{tx_hash}~{merchant_id}"))
        .bind(asset)
        .bind(pay_status)
        .bind(created_at)
        .execute(&state.db)
        .await
        .unwrap();
    }
    token
}

fn tx_hashes(body: &serde_json::Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("`data` must be an array: {body}"))
        .iter()
        .map(|row| {
            let hash = row["tx_hash"].as_str().unwrap();
            hash.split('~').next().unwrap().to_string()
        })
        .collect()
}

async fn hashes_for(app: &axum::Router, token: &str, path: &str) -> Vec<String> {
    let (status, body) = send(app.clone(), "GET", path, Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "{path} failed: {body}");
    let mut hashes = tx_hashes(&body);
    hashes.sort_unstable();
    hashes
}

#[tokio::test]
async fn transactions_from_only_and_to_only_are_independent_bounds() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_payments(
        &state,
        &app,
        "tx_range_one_sided",
        &[
            ("2025-02-28T12:00:00Z".into(), "r1_feb".into(), "XLM", "confirmed"),
            ("2025-03-15T12:00:00Z".into(), "r1_mar".into(), "XLM", "confirmed"),
            ("2025-04-10T12:00:00Z".into(), "r1_apr".into(), "XLM", "confirmed"),
        ],
    )
    .await;

    assert_eq!(
        hashes_for(&app, &token, "/transactions?from=2025-03-01").await,
        ["r1_apr", "r1_mar"],
        "`from` alone means \"on or after\""
    );
    assert_eq!(
        hashes_for(&app, &token, "/transactions?to=2025-03-31").await,
        ["r1_feb", "r1_mar"],
        "`to` alone means \"on or before\""
    );
}

#[tokio::test]
async fn transactions_range_accepts_rfc3339_bounds_and_is_inclusive_at_both_ends() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_payments(
        &state,
        &app,
        "tx_range_rfc3339",
        &[
            ("2025-03-15T11:59:59Z".into(), "r2_before".into(), "XLM", "confirmed"),
            ("2025-03-15T12:00:00Z".into(), "r2_exact".into(), "XLM", "confirmed"),
            ("2025-03-15T12:00:01Z".into(), "r2_after".into(), "XLM", "confirmed"),
        ],
    )
    .await;

    assert_eq!(
        hashes_for(
            &app,
            &token,
            "/transactions?from=2025-03-15T12:00:00Z&to=2025-03-15T12:00:00Z"
        )
        .await,
        ["r2_exact"],
        "an instant bound is inclusive on both ends"
    );
}

#[tokio::test]
async fn transactions_range_composes_with_asset_and_status_filters() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_payments(
        &state,
        &app,
        "tx_range_compose",
        &[
            ("2025-03-10T09:00:00Z".into(), "r3_xlm_ok".into(), "XLM", "confirmed"),
            ("2025-03-11T09:00:00Z".into(), "r3_xlm_new".into(), "XLM", "detected"),
            ("2025-03-12T09:00:00Z".into(), "r3_cngn_ok".into(), "cNGN", "confirmed"),
            ("2025-05-01T09:00:00Z".into(), "r3_xlm_out".into(), "XLM", "confirmed"),
        ],
    )
    .await;
    let march = "from=2025-03-01&to=2025-03-31";

    assert_eq!(
        hashes_for(&app, &token, &format!("/transactions?{march}&asset=XLM")).await,
        ["r3_xlm_new", "r3_xlm_ok"]
    );
    assert_eq!(
        hashes_for(&app, &token, &format!("/transactions?{march}&status=confirmed")).await,
        ["r3_cngn_ok", "r3_xlm_ok"]
    );
    assert_eq!(
        hashes_for(
            &app,
            &token,
            &format!("/transactions?{march}&asset=XLM&status=confirmed")
        )
        .await,
        ["r3_xlm_ok"]
    );
}

#[tokio::test]
async fn transactions_empty_range_is_200_with_no_rows() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_payments(
        &state,
        &app,
        "tx_range_empty",
        &[("2025-03-10T09:00:00Z".into(), "r4_mar".into(), "XLM", "confirmed")],
    )
    .await;

    let (status, body) = send(
        app.clone(),
        "GET",
        "/transactions?from=2024-01-01&to=2024-01-31",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], json!([]), "{body}");
    assert!(body["next_cursor"].is_null(), "{body}");
}

/// #1619 — the cursor must keep working while a range is active: following
/// `next_cursor` walks every row in the range exactly once, newest first, and
/// never leaks a row from outside it.
///
/// Ignored until a maintainer applies the `src/` change: today the range branch
/// of `transactions::list` ignores `cursor` and returns every row oldest-first.
#[tokio::test]
#[ignore = "#1619: awaiting maintainer change in src/api/transactions.rs and src/services/payments.rs (docs/proposals/1619-transactions-range-cursor.md)"]
async fn transactions_cursor_paginates_within_a_date_range() {
    let state = state().await;
    let app = aframp::router(state.clone());

    let mut rows: Vec<(String, String, &str, &str)> = vec![
        ("2025-02-27T10:00:00Z".into(), "r5_out_before".into(), "XLM", "confirmed"),
        ("2025-04-02T10:00:00Z".into(), "r5_out_after".into(), "XLM", "confirmed"),
    ];
    let days = ["2025-03-02", "2025-03-09", "2025-03-16", "2025-03-23", "2025-03-30"];
    for (i, day) in days.iter().enumerate() {
        rows.push((format!("{day}T10:00:00Z"), format!("r5_in_{i}"), "XLM", "confirmed"));
    }
    let token = merchant_with_payments(&state, &app, "tx_range_cursor", &rows).await;

    let mut seen: Vec<String> = Vec::new();
    let mut path = "/transactions?from=2025-03-01&to=2025-03-31&limit=2".to_string();
    for _ in 0..10 {
        let (status, body) = send(app.clone(), "GET", &path, Some(&token), None).await;
        assert_eq!(status, StatusCode::OK, "{path} failed: {body}");
        let page = tx_hashes(&body);
        assert!(page.len() <= 2, "page larger than `limit`: {body}");
        seen.extend(page);
        match body["next_cursor"].as_str() {
            Some(cursor) => {
                path = format!("/transactions?from=2025-03-01&to=2025-03-31&limit=2&cursor={cursor}")
            }
            None => break,
        }
    }

    assert_eq!(
        seen,
        ["r5_in_4", "r5_in_3", "r5_in_2", "r5_in_1", "r5_in_0"],
        "every in-range row exactly once, newest first, none from outside"
    );
}

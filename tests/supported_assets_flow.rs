//! #1621 — `GET /balances/supported-assets` lists the assets a merchant can be
//! paid in, `[{ asset, network, min_deposit_stroops }]`, independent of the
//! merchant's balances, so a brand-new merchant can see what to request
//! payment in before any deposit has created a balance row.
//!
//! Ignored until a maintainer adds the route (`src/api/balances.rs`,
//! `src/lib.rs`; `src/` is outside the contributor sandbox, see
//! CONTRIBUTING.md). The contract is in `openapi.yaml` and the design in
//! `docs/proposals/1621-supported-assets-endpoint.md`. Remove the `#[ignore]`
//! attributes with the implementation.

mod common;

use axum::http::StatusCode;
use serde_json::Value;

use common::{ensure_merchant, seed_balance, send, state};

fn entry<'a>(list: &'a [Value], asset: &str) -> &'a Value {
    list.iter()
        .find(|e| e["asset"] == asset)
        .unwrap_or_else(|| panic!("{asset} missing from supported assets: {list:?}"))
}

#[tokio::test]
#[ignore = "#1621: awaiting maintainer implementation of GET /balances/supported-assets (docs/proposals/1621-supported-assets-endpoint.md)"]
async fn a_new_merchant_sees_the_supported_assets() {
    let app = aframp::router(state().await);
    let (token, _) = ensure_merchant(&app, "supported_assets_new").await;

    // No deposit yet: `GET /balance` has nothing to say, this endpoint does.
    let (status, body) = send(
        app.clone(),
        "GET",
        "/balances/supported-assets",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list = body
        .as_array()
        .unwrap_or_else(|| panic!("response must be a bare array: {body}"));

    for asset in ["XLM", "cNGN"] {
        let e = entry(list, asset);
        assert_eq!(e["network"], "stellar", "{e}");
        assert!(
            e["min_deposit_stroops"].as_i64().is_some_and(|n| n >= 0),
            "min_deposit_stroops must be a non-negative integer: {e}"
        );
        assert_eq!(
            e.as_object().unwrap().len(),
            3,
            "exactly {{ asset, network, min_deposit_stroops }}: {e}"
        );
    }
}

#[tokio::test]
#[ignore = "#1621: awaiting maintainer implementation of GET /balances/supported-assets (docs/proposals/1621-supported-assets-endpoint.md)"]
async fn supported_assets_are_unique_and_do_not_depend_on_balances() {
    let state = state().await;
    let db = state.db.clone();
    let app = aframp::router(state);
    let (token_a, _) = ensure_merchant(&app, "supported_assets_a").await;
    let (token_b, merchant_b) = ensure_merchant(&app, "supported_assets_b").await;

    // Give merchant B a balance; the answer must not change.
    seed_balance(&db, &merchant_b, "XLM", 5_000).await;

    let (status_a, list_a) = send(
        app.clone(),
        "GET",
        "/balances/supported-assets",
        Some(&token_a),
        None,
    )
    .await;
    let (status_b, list_b) = send(
        app.clone(),
        "GET",
        "/balances/supported-assets",
        Some(&token_b),
        None,
    )
    .await;
    assert_eq!(status_a, StatusCode::OK, "{list_a}");
    assert_eq!(status_b, StatusCode::OK, "{list_b}");
    assert_eq!(list_a, list_b, "the list is the same for every merchant");

    let mut assets: Vec<&str> = list_a
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["asset"].as_str().unwrap())
        .collect();
    let before = assets.len();
    assets.sort_unstable();
    assets.dedup();
    assert_eq!(assets.len(), before, "no asset may be listed twice: {list_a}");
}

#[tokio::test]
#[ignore = "#1621: awaiting maintainer implementation of GET /balances/supported-assets (docs/proposals/1621-supported-assets-endpoint.md)"]
async fn supported_assets_require_authentication() {
    let app = aframp::router(state().await);
    let (status, _) = send(app, "GET", "/balances/supported-assets", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

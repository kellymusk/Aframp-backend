//! #1650 — concurrent calls to `record_deposit` with the same
//! `(tx_hash, wallet_address)` must produce exactly one payment row.
//!
//! The implementation uses `INSERT ... ON CONFLICT (tx_hash, wallet_address)
//! DO NOTHING RETURNING *` so there is no SELECT-then-INSERT race.  This test
//! fires several tasks simultaneously and asserts the database ends up with a
//! single row for the compound key.

mod common;

use aframp::models::NewPayment;
use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn concurrent_record_deposit_produces_exactly_one_row() {
    let state = common::state().await;
    let app = aframp::router(state.clone());

    let (token, merchant_id) =
        common::ensure_merchant(&app, "concurrent_deposit").await;

    let (status, wallet) = common::send(
        app,
        "POST",
        "/wallet/create",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet creation failed: {wallet}");

    let merchant_id: Uuid = merchant_id.parse().unwrap();
    let wallet_id: Uuid =
        sqlx::query_scalar("SELECT id FROM wallets WHERE merchant_id = $1")
            .bind(merchant_id)
            .fetch_one(&state.db)
            .await
            .unwrap();

    let wallet_address = wallet["address"].as_str().unwrap().to_string();
    let tx_hash = format!("concurrent_deposit_{}", Uuid::new_v4().simple());

    let payment = NewPayment {
        merchant_id,
        wallet_id,
        wallet_address: wallet_address.clone(),
        tx_hash: tx_hash.clone(),
        amount_stroops: 10_000_000,
        asset: "XLM".to_string(),
        network: "stellar".to_string(),
    };

    // Fire 10 concurrent inserts for the same (tx_hash, wallet_address).
    let tasks: Vec<_> = (0..10)
        .map(|_| {
            let db = state.db.clone();
            let p = payment.clone();
            tokio::spawn(async move {
                aframp::services::payments::record_deposit(&db, p).await
            })
        })
        .collect();

    // Collect results without the `futures` crate — join each handle in turn.
    let mut results = Vec::with_capacity(tasks.len());
    for handle in tasks {
        results.push(handle.await.expect("task panicked"));
    }

    for r in &results {
        // Every call must succeed — ON CONFLICT makes duplicate inserts a no-op.
        assert!(r.is_ok(), "record_deposit returned an error: {:?}", r);
    }

    // Exactly one row in the database for this compound key.
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM payments WHERE tx_hash = $1 AND wallet_address = $2",
    )
    .bind(&tx_hash)
    .bind(&wallet_address)
    .fetch_one(&state.db)
    .await
    .unwrap();

    assert_eq!(
        count, 1,
        "expected exactly 1 payment row for the compound key, found {count}"
    );

    // All calls must have returned the same payment id.
    let ids: std::collections::HashSet<uuid::Uuid> = results
        .into_iter()
        .map(|r| r.unwrap().id)
        .collect();
    assert_eq!(ids.len(), 1, "all calls should return the same payment id");
}

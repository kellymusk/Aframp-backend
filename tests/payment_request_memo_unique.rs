//! #1620 — two payment requests must never share a memo, because a deposit is
//! matched to a request by `(wallet, memo, asset)` and a shared memo would
//! settle whichever row the lookup happened to return first.
//!
//! The guarantee already lives in the schema: `payment_requests.memo` is
//! `TEXT NOT NULL UNIQUE` (migration `0004_payment_requests.sql`), which is
//! stricter than the `UNIQUE (wallet_id, memo) WHERE status = 'pending'` index
//! the issue proposes — a partial index would also let a second row reuse the
//! memo of a paid, expired or cancelled request. These tests pin it down so a
//! future migration cannot quietly weaken it.

mod common;

use axum::http::StatusCode;
use serde_json::json;
use uuid::Uuid;

use common::{ensure_merchant, send, state};

/// Postgres SQLSTATE for `unique_violation`.
const UNIQUE_VIOLATION: &str = "23505";

fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| code == UNIQUE_VIOLATION)
}

const INSERT_REQUEST: &str = "INSERT INTO payment_requests
       (merchant_id, wallet_id, amount_stroops, asset, memo, status, expires_at)
     VALUES ($1, $2, 10000000, 'XLM', $3, $4, now() + interval '1 hour')";

async fn merchant_with_wallet(app: &axum::Router, seed: &str) -> String {
    let (token, _) = ensure_merchant(app, seed).await;
    let (status, wallet) = send(
        app.clone(),
        "POST",
        "/wallet/create",
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wallet create failed: {wallet}");
    token
}

/// Creates a payment request through the API and returns the ids a second,
/// conflicting row would need: (merchant_id, wallet_id, memo).
async fn create_request(
    app: &axum::Router,
    db: &sqlx::PgPool,
    token: &str,
) -> (Uuid, Uuid, String) {
    let (status, created) = send(
        app.clone(),
        "POST",
        "/payment-requests",
        Some(token),
        Some(json!({ "amount_stroops": 10_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    let id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    sqlx::query_as("SELECT merchant_id, wallet_id, memo FROM payment_requests WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_second_pending_request_cannot_reuse_a_memo_on_the_same_wallet() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_wallet(&app, "pr_memo_dup_pending").await;
    let (merchant_id, wallet_id, memo) = create_request(&app, &state.db, &token).await;

    let err = sqlx::query(INSERT_REQUEST)
        .bind(merchant_id)
        .bind(wallet_id)
        .bind(&memo)
        .bind("pending")
        .execute(&state.db)
        .await
        .expect_err("a second pending request with the same memo must be rejected");
    assert!(is_unique_violation(&err), "expected a unique violation: {err}");

    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM payment_requests WHERE memo = $1")
        .bind(&memo)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 1, "exactly one request may hold the memo");
}

#[tokio::test]
async fn a_memo_stays_reserved_after_its_request_is_no_longer_pending() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_wallet(&app, "pr_memo_dup_settled").await;
    let (merchant_id, wallet_id, memo) = create_request(&app, &state.db, &token).await;

    sqlx::query("UPDATE payment_requests SET status = 'expired' WHERE memo = $1")
        .bind(&memo)
        .execute(&state.db)
        .await
        .unwrap();

    // A partial `WHERE status = 'pending'` index would allow this; the
    // table-wide UNIQUE does not, so a late deposit carrying the old memo can
    // never be attributed to a newer request.
    let err = sqlx::query(INSERT_REQUEST)
        .bind(merchant_id)
        .bind(wallet_id)
        .bind(&memo)
        .bind("pending")
        .execute(&state.db)
        .await
        .expect_err("the memo of an expired request must not be reusable");
    assert!(is_unique_violation(&err), "expected a unique violation: {err}");
}

#[tokio::test]
async fn two_concurrent_inserts_of_the_same_memo_yield_exactly_one_row() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_wallet(&app, "pr_memo_race").await;
    // Any real request gives us a valid (merchant, wallet) pair to race on.
    let (merchant_id, wallet_id, _) = create_request(&app, &state.db, &token).await;

    let memo = format!("race-{}", Uuid::new_v4().simple());
    let insert = |db: sqlx::PgPool| {
        let memo = memo.clone();
        async move {
            sqlx::query(INSERT_REQUEST)
                .bind(merchant_id)
                .bind(wallet_id)
                .bind(memo)
                .bind("pending")
                .execute(&db)
                .await
        }
    };
    let (a, b) = tokio::join!(insert(state.db.clone()), insert(state.db.clone()));

    let outcomes = [a, b];
    let succeeded = outcomes.iter().filter(|r| r.is_ok()).count();
    assert_eq!(succeeded, 1, "exactly one concurrent insert may win: {outcomes:?}");
    let loser = outcomes.iter().find_map(|r| r.as_ref().err()).unwrap();
    assert!(
        is_unique_violation(loser),
        "the loser must fail with a unique violation, got: {loser}"
    );

    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM payment_requests WHERE memo = $1")
        .bind(&memo)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn concurrent_payment_request_creation_never_shares_a_memo() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let token = merchant_with_wallet(&app, "pr_memo_concurrent_api").await;

    const CONCURRENT: usize = 20;
    let results = futures_util::future::join_all((0..CONCURRENT).map(|_| {
        send(
            app.clone(),
            "POST",
            "/payment-requests",
            Some(&token),
            Some(json!({ "amount_stroops": 10_000_000 })),
        )
    }))
    .await;

    let mut memos = std::collections::HashSet::new();
    for (status, created) in &results {
        assert_eq!(*status, StatusCode::OK, "create failed: {created}");
        let memo = created["memo"].as_str().unwrap().to_string();
        assert!(memos.insert(memo.clone()), "memo {memo} was issued twice");
    }
    assert_eq!(memos.len(), CONCURRENT);

    // The stored rows agree: one distinct memo per request, none shared.
    let (total, distinct): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT memo)
           FROM payment_requests
          WHERE memo = ANY($1)",
    )
    .bind(memos.iter().cloned().collect::<Vec<_>>())
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!((total, distinct), (CONCURRENT as i64, CONCURRENT as i64));
}

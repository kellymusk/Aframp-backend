//! #1239 — balances::apply_delta must never drive a balance below zero.
//!
//! `apply_delta` itself has no floor check, so the guard is the DB CHECK
//! constraint from `migrations/0021_*`.

mod common;

use aframp::models::UpdateBalance;
use aframp::models::NewWithdrawal;
use aframp::services::{balances, withdrawals};
use uuid::Uuid;

use common::{available_balance, ensure_merchant, seed_balance, state};

#[tokio::test]
async fn positive_delta_restores_funds() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (_, merchant_id) = ensure_merchant(&app, "bal_nonneg_pos").await;
    seed_balance(&state.db, &merchant_id, "XLM", 100).await;

    balances::apply_delta(
        &state.db,
        &UpdateBalance {
            merchant_id: Uuid::parse_str(&merchant_id).unwrap(),
            asset: "XLM".into(),
            available_delta: 50,
            pending_delta: 0,
        },
    )
    .await
    .expect("positive delta must succeed");

    assert_eq!(available_balance(&state.db, &merchant_id, "XLM").await, 150);
}

#[tokio::test]
async fn negative_delta_below_zero_is_rejected_and_balance_unchanged() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (_, merchant_id) = ensure_merchant(&app, "bal_nonneg_neg").await;
    seed_balance(&state.db, &merchant_id, "XLM", 100).await;

    let err = balances::apply_delta(
        &state.db,
        &UpdateBalance {
            merchant_id: Uuid::parse_str(&merchant_id).unwrap(),
            asset: "XLM".into(),
            available_delta: -101,
            pending_delta: 0,
        },
    )
    .await
    .expect_err("pushing available below zero must fail");

    let constraint = err
        .as_database_error()
        .and_then(|e| e.constraint())
        .map(str::to_owned);
    assert_eq!(
        constraint.as_deref(),
        Some("check_available_non_negative"),
        "expected a descriptive CHECK violation, got {err}"
    );
    assert_eq!(available_balance(&state.db, &merchant_id, "XLM").await, 100);
}

#[tokio::test]
async fn concurrent_withdrawals_serialize_on_the_balance_row() {
    let state = state().await;
    let app = aframp::router(state.clone());
    let (_, merchant_id) = ensure_merchant(&app, "bal_nonneg_concurrent").await;
    seed_balance(&state.db, &merchant_id, "cNGN", 10_000_000).await;
    let merchant_id = Uuid::parse_str(&merchant_id).unwrap();

    let withdrawal = |amount| NewWithdrawal {
        merchant_id,
        amount_stroops: amount,
        asset: "cNGN".into(),
        bank_code: "058".into(),
        account_number: "0123456789".into(),
        idempotency_key: None,
    };

    // The guarded UPDATE (`available >= amount`) takes a row lock in Postgres.
    // The second 60% request therefore observes the first committed debit and
    // cannot double-spend the same balance.
    let (first, second) = tokio::join!(
        withdrawals::create_withdrawal(
            &state.db,
            state.payment_provider.as_ref(),
            withdrawal(6_000_000),
            None,
        ),
        withdrawals::create_withdrawal(
            &state.db,
            state.payment_provider.as_ref(),
            withdrawal(6_000_000),
            None,
        ),
    );
    let outcomes = [first, second];
    assert_eq!(
        outcomes.iter().filter(|result| result.is_ok()).count(),
        1,
        "exactly one withdrawal should acquire enough balance"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result, &Err(withdrawals::WithdrawalError::InsufficientBalance)))
            .count(),
        1,
        "the losing request must return InsufficientBalance"
    );
    assert_eq!(available_balance(&state.db, &merchant_id.to_string(), "cNGN").await, 4_000_000);
}

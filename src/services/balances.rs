use sqlx::PgPool;
use uuid::Uuid;

use crate::models::{Balance, UpdateBalance};

#[tracing::instrument(skip_all, err, fields(merchant_id = %merchant_id))]
pub async fn get_balances(db: &PgPool, merchant_id: Uuid) -> Result<Vec<Balance>, sqlx::Error> {
    sqlx::query_as::<_, Balance>(
        "SELECT merchant_id, asset, available, pending, updated_at, last_deposit_at
           FROM balances
          WHERE merchant_id = $1",
    )
    .bind(merchant_id)
    .fetch_all(db)
    .await
}

#[tracing::instrument(skip_all, err, fields(merchant_id = %delta.merchant_id, asset = %delta.asset))]
/// Unconditionally adds `delta` to a balance row, creating it if needed.
///
/// Only for credits and for moving funds `pending -> available` (the deposit
/// worker is the sole caller). Debits of `available` must go through the
/// guarded `available >= amount` update in `services::withdrawals`; the
/// `check_available_non_negative` constraint (migration 0021) rejects any write that would
/// take `available` below zero.
pub async fn apply_delta(db: &PgPool, delta: &UpdateBalance) -> Result<(), sqlx::Error> {
    // `apply_delta` is intentionally a credit/move primitive, not a general
    // balance mutation. Rejecting invalid signs here prevents a caller from
    // turning a deposit credit into a silent debit.
    let valid_delta = (delta.available_delta > 0 && delta.pending_delta == 0)
        || (delta.available_delta == 0 && delta.pending_delta > 0)
        || (delta.available_delta > 0
            && delta.pending_delta < 0
            && delta.pending_delta.checked_neg() == Some(delta.available_delta));
    if !valid_delta {
        return Err(sqlx::Error::Protocol(
            "apply_delta requires a positive credit or an equal pending-to-available move"
                .to_owned(),
        ));
    }

    // Not a single INSERT .. ON CONFLICT DO UPDATE: Postgres checks the
    // proposed INSERT row against the non-negative CHECK constraints before
    // resolving the conflict, so a negative delta (e.g. pending -> available)
    // would always be rejected. Ensure the row exists, then apply the delta;
    // the CHECK still rejects any delta that would drive a balance negative.
    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO balances (merchant_id, asset, available, pending)
         VALUES ($1, $2, 0, 0)
         ON CONFLICT (merchant_id, asset) DO NOTHING",
    )
    .bind(delta.merchant_id)
    .bind(&delta.asset)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE balances
            SET available = available + $3,
                pending = pending + $4,
                updated_at = now()
          WHERE merchant_id = $1 AND asset = $2",
    )
    .bind(delta.merchant_id)
    .bind(&delta.asset)
    .bind(delta.available_delta)
    .bind(delta.pending_delta)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Credits an already confirmed deposit directly to the merchant's `available`
/// balance in a single UPSERT. `pending` is never touched.
///
/// This is intentional, not a stopgap for confirmation depth. Deposits that
/// still have to wait for `STELLAR_MIN_CONFIRMATIONS` don't go through here:
/// they are held in `pending` and moved to `available` by
/// `services::payments::promote_confirmed`. Don't call this for a deposit that
/// was already credited to `pending`, or it will be counted twice.
///
/// Also stamps `last_deposit_at = now()` (#1596) so `GET /balance` can report
/// when the merchant last received a deposit for this asset.
pub async fn credit_confirmed_deposit(
    db: &PgPool,
    merchant_id: Uuid,
    asset: &str,
    amount: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO balances (merchant_id, asset, available, pending, last_deposit_at)
         VALUES ($1, $2, $3, 0, now())
         ON CONFLICT (merchant_id, asset)
         DO UPDATE SET
           available = balances.available + $3,
           updated_at = now(),
           last_deposit_at = now()",
    )
    .bind(merchant_id)
    .bind(asset)
    .bind(amount)
    .execute(db)
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test]
    async fn credit_confirmed_deposit_sets_available_balance(db: PgPool) {
        // balances.merchant_id references merchants, which references users.
        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash, name) VALUES ('balance@example.com', 'x', 'Balance Test')
             RETURNING id",
        )
        .fetch_one(&db)
        .await
        .expect("user inserted");
        let merchant_id: Uuid = sqlx::query_scalar(
            "INSERT INTO merchants (user_id, name) VALUES ($1, 'Balance Test') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(&db)
        .await
        .expect("merchant inserted");

        credit_confirmed_deposit(&db, merchant_id, "USDC", 1_000)
            .await
            .expect("first deposit credit should succeed");

        let balances = get_balances(&db, merchant_id)
            .await
            .expect("balances should be readable");
        assert_eq!(balances.len(), 1);
        assert_eq!(balances[0].asset, "USDC");
        assert_eq!(balances[0].available, 1_000);
        assert_eq!(balances[0].pending, 0);

        // A second deposit should accumulate onto the existing row.
        credit_confirmed_deposit(&db, merchant_id, "USDC", 500)
            .await
            .expect("second deposit credit should succeed");

        let balances = get_balances(&db, merchant_id)
            .await
            .expect("balances should be readable");
        assert_eq!(balances.len(), 1);
        assert_eq!(balances[0].available, 1_500);
        assert_eq!(balances[0].pending, 0);
    }

    /// #1682: a confirmed deposit goes to `available` only; funds from other
    /// deposits still awaiting confirmations stay in `pending`.
    #[sqlx::test]
    async fn credit_confirmed_deposit_leaves_pending_untouched(db: PgPool) {
        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash, name) VALUES ('pending@example.com', 'x', 'Pending Test')
             RETURNING id",
        )
        .fetch_one(&db)
        .await
        .expect("user inserted");
        let merchant_id: Uuid = sqlx::query_scalar(
            "INSERT INTO merchants (user_id, name) VALUES ($1, 'Pending Test') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(&db)
        .await
        .expect("merchant inserted");

        // Another deposit is still waiting for confirmations.
        apply_delta(
            &db,
            &UpdateBalance {
                merchant_id,
                asset: "XLM".into(),
                available_delta: 0,
                pending_delta: 700,
            },
        )
        .await
        .expect("pending credit should succeed");

        credit_confirmed_deposit(&db, merchant_id, "XLM", 1_000)
            .await
            .expect("deposit credit should succeed");

        let balances = get_balances(&db, merchant_id)
            .await
            .expect("balances should be readable");
        assert_eq!(balances.len(), 1);
        assert_eq!(balances[0].available, 1_000);
        assert_eq!(balances[0].pending, 700);
    }

    /// #1596: confirming a deposit stamps `last_deposit_at`, and a later
    /// deposit moves it forward.
    #[sqlx::test]
    async fn credit_confirmed_deposit_sets_last_deposit_at(db: PgPool) {
        let user_id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (email, password_hash, name) VALUES ('last-deposit@example.com', 'x', 'Last Deposit')
             RETURNING id",
        )
        .fetch_one(&db)
        .await
        .expect("user inserted");
        let merchant_id: Uuid = sqlx::query_scalar(
            "INSERT INTO merchants (user_id, name) VALUES ($1, 'Last Deposit') RETURNING id",
        )
        .bind(user_id)
        .fetch_one(&db)
        .await
        .expect("merchant inserted");

        // A balance row that has never seen a deposit reports NULL.
        sqlx::query("INSERT INTO balances (merchant_id, asset) VALUES ($1, 'XLM')")
            .bind(merchant_id)
            .execute(&db)
            .await
            .expect("balance row inserted");
        let balances = get_balances(&db, merchant_id).await.unwrap();
        assert_eq!(balances[0].last_deposit_at, None);

        let before = chrono::Utc::now() - chrono::Duration::seconds(5);
        credit_confirmed_deposit(&db, merchant_id, "XLM", 1_000)
            .await
            .expect("deposit credit should succeed");
        let first = get_balances(&db, merchant_id).await.unwrap()[0]
            .last_deposit_at
            .expect("last_deposit_at set after a confirmed deposit");
        assert!(first >= before, "last_deposit_at is the credit time");

        credit_confirmed_deposit(&db, merchant_id, "XLM", 500)
            .await
            .expect("second deposit credit should succeed");
        let second = get_balances(&db, merchant_id).await.unwrap()[0]
            .last_deposit_at
            .expect("last_deposit_at still set");
        assert!(second >= first, "a later deposit moves last_deposit_at forward");
    }
}

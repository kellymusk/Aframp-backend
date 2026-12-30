use crate::pagination::{Cursor, Page};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::{
    AdminAuditLogRow, AdminMerchantRow, AdminOverview, AdminPaymentRequestRow, AdminTransactionRow, AdminUserRow,
    AdminWalletRow, AdminWithdrawalRow, AssetTotal, Merchant, StatusCount,
};
use crate::services::{payments, users};

/// Every aggregate behind `GET /admin/overview`, as one statement.
///
/// Rows are `(kind, key, a, b)`: `users` / `merchants` / `wallets` carry their
/// count in `a`; `balances` carries `available` in `a` and `pending` in `b`
/// keyed by asset; the `*_by_status` kinds carry the count in `a` keyed by
/// status. `ORDER BY 1, 2` keeps each group in the order the separate
/// `ORDER BY asset` / `ORDER BY status` queries used to give.
const OVERVIEW_SQL: &str = "
    SELECT 'users' AS kind, ''::text AS key, count(*)::bigint AS a, 0::bigint AS b FROM users
    UNION ALL
    SELECT 'merchants', ''::text, count(*)::bigint, 0::bigint FROM merchants
    UNION ALL
    SELECT 'wallets', ''::text, count(*)::bigint, 0::bigint FROM wallets
    UNION ALL
    SELECT 'balances', asset::text, coalesce(sum(available), 0)::bigint,
           coalesce(sum(pending), 0)::bigint
      FROM balances GROUP BY asset
    UNION ALL
    SELECT 'payments', status::text, count(*)::bigint, 0::bigint FROM payments GROUP BY status
    UNION ALL
    SELECT 'withdrawals', status::text, count(*)::bigint, 0::bigint FROM withdrawals GROUP BY status
    UNION ALL
    SELECT 'payment_requests', status::text, count(*)::bigint, 0::bigint
      FROM payment_requests GROUP BY status
    ORDER BY 1, 2";

/// Admin dashboard aggregates.
///
/// **Consistency guarantee (#1613).** All totals come from one SQL statement
/// ([`OVERVIEW_SQL`]), and Postgres evaluates a statement against a single
/// snapshot: every branch of the `UNION ALL` sees exactly the same committed
/// rows. A row committed while the overview runs is therefore either in every
/// aggregate it affects or in none, so the totals always add up. The earlier
/// version ran the counts as separate queries, each with its own snapshot
/// under the default `READ COMMITTED` level, so a commit between two of them
/// showed up in one total and not the other.
///
/// Doing it in one statement rather than inside a `REPEATABLE READ`
/// transaction keeps it to one round-trip: a transaction pins one connection,
/// which cannot overlap queries, so seven queries would be seven sequential
/// round-trips. [`overview_in_transaction`] is the transactional equivalent.
pub async fn overview(db: &PgPool) -> Result<AdminOverview, sqlx::Error> {
    let rows: Vec<(String, String, i64, i64)> =
        sqlx::query_as(OVERVIEW_SQL).fetch_all(db).await?;

    let mut overview = AdminOverview {
        total_users: 0,
        total_merchants: 0,
        total_wallets: 0,
        balances_by_asset: Vec::new(),
        payments_by_status: Vec::new(),
        withdrawals_by_status: Vec::new(),
        payment_requests_by_status: Vec::new(),
    };
    for (kind, key, a, b) in rows {
        let by_status = |status: String| StatusCount { status, count: a };
        match kind.as_str() {
            "users" => overview.total_users = a,
            "merchants" => overview.total_merchants = a,
            "wallets" => overview.total_wallets = a,
            "balances" => overview.balances_by_asset.push(AssetTotal {
                asset: key,
                available: a,
                pending: b,
            }),
            "payments" => overview.payments_by_status.push(by_status(key)),
            "withdrawals" => overview.withdrawals_by_status.push(by_status(key)),
            "payment_requests" => overview.payment_requests_by_status.push(by_status(key)),
            _ => {}
        }
    }
    Ok(overview)
}

/// Snapshot-consistent overview: every aggregate is read inside one
/// `REPEATABLE READ` transaction so concurrent multi-row writers cannot expose
/// a torn view.
///
/// The isolation level is what makes it consistent. Postgres' default,
/// `READ COMMITTED`, takes a fresh snapshot for every statement even inside a
/// `BEGIN`/`COMMIT`, which would leave the torn view this function exists to
/// prevent. `REPEATABLE READ` pins the snapshot at the first query, and
/// `READ ONLY` lets the transaction commit without serialization failures.
pub async fn overview_in_transaction(db: &PgPool) -> Result<AdminOverview, sqlx::Error> {
    let mut tx = db.begin().await?;
    // Must be the first statement of the transaction.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;

    let total_users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    let total_merchants: i64 = sqlx::query_scalar("SELECT count(*) FROM merchants")
        .fetch_one(&mut *tx)
        .await?;
    let total_wallets: i64 = sqlx::query_scalar("SELECT count(*) FROM wallets")
        .fetch_one(&mut *tx)
        .await?;

    let balances_by_asset = sqlx::query_as::<_, AssetTotal>(
        "SELECT asset, coalesce(sum(available), 0) AS available, coalesce(sum(pending), 0) AS pending
         FROM balances
         GROUP BY asset
         ORDER BY asset",
    )
    .fetch_all(&mut *tx)
    .await?;

    let payments_by_status = sqlx::query_as::<_, StatusCount>(
        "SELECT status, count(*) FROM payments GROUP BY status ORDER BY status",
    )
    .fetch_all(&mut *tx)
    .await?;

    let withdrawals_by_status = sqlx::query_as::<_, StatusCount>(
        "SELECT status, count(*) FROM withdrawals GROUP BY status ORDER BY status",
    )
    .fetch_all(&mut *tx)
    .await?;

    let payment_requests_by_status = sqlx::query_as::<_, StatusCount>(
        "SELECT CASE WHEN status = 'pending' AND expires_at < now() THEN 'expired' ELSE status END AS status,
                count(*)
           FROM payment_requests GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(AdminOverview {
        total_users,
        total_merchants,
        total_wallets,
        balances_by_asset,
        payments_by_status,
        withdrawals_by_status,
        payment_requests_by_status,
    })
}

/// List users with cursor pagination and an optional operator search term.
///
/// When `search` is `Some(q)` (trimmed, non-empty) the result set is filtered
/// to users matching either:
/// - `email` prefix, case-insensitive (`lower(email) LIKE lower($q) || '%'`), or
/// - `phone_number` exact match or prefix (`phone_number LIKE $q || '%'`).
///
/// Index requirements for the search path:
/// - `CREATE INDEX ... ON users (lower(email) text_pattern_ops)` so the
///   case-insensitive prefix match can use an index range scan.
/// - `CREATE INDEX ... ON users (phone_number text_pattern_ops)` for the
///   phone prefix match (also serves exact matches).
///
/// Cursor pagination is preserved: the `(created_at, id)` keyset predicate is
/// applied together with the search filter.
pub async fn users(
    db: &PgPool,
    limit: i64,
    cursor: Option<Cursor>,
    search: Option<&str>,
) -> Result<Page<AdminUserRow>, sqlx::Error> {
    let search = search.map(str::trim).filter(|q| !q.is_empty());
    let rows = sqlx::query_as::<_, AdminUserRow>(
        "SELECT u.id, u.email, u.name, u.is_admin, u.created_at,
                m.id AS merchant_id, m.name AS merchant_name
         FROM users u
         LEFT JOIN merchants m ON m.user_id = u.id
         WHERE ($1::timestamptz IS NULL OR (u.created_at, u.id) < ($1, $2::uuid))
           AND ($3::text IS NULL
                OR lower(u.email) LIKE lower($3) || '%'
                OR u.phone_number LIKE $3 || '%')
         ORDER BY u.created_at DESC, u.id DESC
         LIMIT $4",
    )
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(search)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

/// Look up one user for an admin support or compliance request.
pub async fn user(db: &PgPool, id: Uuid) -> Result<Option<AdminUserRow>, sqlx::Error> {
    sqlx::query_as::<_, AdminUserRow>(
        "SELECT u.id, u.email, u.name, u.is_admin, u.created_at,
                m.id AS merchant_id, m.name AS merchant_name
         FROM users u
         LEFT JOIN merchants m ON m.user_id = u.id
         WHERE u.id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await
/// Audit log entries, newest first, optionally only those with `action`
/// (for example `failed_login`).
pub async fn audit_log(
    db: &PgPool,
    limit: i64,
    cursor: Option<Cursor>,
    action: Option<&str>,
) -> Result<Page<AdminAuditLogRow>, sqlx::Error> {
    let action = action.map(str::trim).filter(|a| !a.is_empty());
    let rows = sqlx::query_as::<_, AdminAuditLogRow>(
        "SELECT id, admin_user_id, action, resource_type, resource_id, ip_address, reason, created_at
         FROM admin_audit_log
         WHERE ($1::timestamptz IS NULL OR (created_at, id) < ($1, $2::uuid))
           AND ($3::text IS NULL OR action = $3)
         ORDER BY created_at DESC, id DESC
         LIMIT $4",
    )
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(action)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

pub async fn merchants(
    db: &PgPool,
    limit: i64,
    cursor: Option<Cursor>,
) -> Result<Page<AdminMerchantRow>, sqlx::Error> {
    let rows = sqlx::query_as::<_, AdminMerchantRow>(
        "SELECT m.id, m.name, m.user_id AS owner_user_id, u.email AS owner_email, m.created_at,
                (SELECT w.address FROM wallets w
                 WHERE w.merchant_id = m.id
                 ORDER BY w.created_at DESC
                 LIMIT 1) AS wallet_address
         FROM merchants m
         JOIN users u ON u.id = m.user_id
         WHERE ($1::timestamptz IS NULL OR (m.created_at, m.id) < ($1, $2::uuid))
         ORDER BY m.created_at DESC, m.id DESC
         LIMIT $3",
    )
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

pub async fn wallets(
    db: &PgPool,
    limit: i64,
    cursor: Option<Cursor>,
) -> Result<Page<AdminWalletRow>, sqlx::Error> {
    let rows = sqlx::query_as::<_, AdminWalletRow>(
        "SELECT w.id, w.merchant_id, m.name AS merchant_name, w.address, w.network, w.created_at
         FROM wallets w
         JOIN merchants m ON m.id = w.merchant_id
         WHERE ($1::timestamptz IS NULL OR (w.created_at, w.id) < ($1, $2::uuid))
         ORDER BY w.created_at DESC, w.id DESC
         LIMIT $3",
    )
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

/// Returns a cursor-paginated wallet list scoped to one merchant.
pub async fn merchant_wallets(
    db: &PgPool,
    merchant_id: Uuid,
    limit: i64,
    cursor: Option<Cursor>,
) -> Result<Page<AdminWalletRow>, sqlx::Error> {
    let rows = sqlx::query_as::<_, AdminWalletRow>(
        "SELECT w.id, w.merchant_id, m.name AS merchant_name, w.address, w.network, w.created_at
           FROM wallets w
           JOIN merchants m ON m.id = w.merchant_id
          WHERE w.merchant_id = $1
            AND ($2::timestamptz IS NULL OR (w.created_at, w.id) < ($2, $3::uuid))
          ORDER BY w.created_at DESC, w.id DESC
          LIMIT $4",
    )
    .bind(merchant_id)
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

pub async fn transactions(
    db: &PgPool,
    limit: i64,
    cursor: Option<Cursor>,
) -> Result<Page<AdminTransactionRow>, sqlx::Error> {
    let rows = sqlx::query_as::<_, AdminTransactionRow>(
        "SELECT p.id, p.merchant_id, m.name AS merchant_name, p.wallet_address, p.tx_hash,
                p.amount_stroops, p.asset, p.network, p.status, p.confirmations,
                p.created_at, p.updated_at, p.flagged
         FROM payments p
         JOIN merchants m ON m.id = p.merchant_id
         WHERE ($1::timestamptz IS NULL OR (p.created_at, p.id) < ($1, $2::uuid))
         ORDER BY p.created_at DESC, p.id DESC
         LIMIT $3",
    )
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

pub async fn transaction_by_id(
    db: &PgPool,
    id: Uuid,
) -> Result<Option<AdminTransactionRow>, sqlx::Error> {
    sqlx::query_as::<_, AdminTransactionRow>(
        "SELECT p.id, p.merchant_id, m.name AS merchant_name, p.wallet_address, p.tx_hash,
                p.amount_stroops, p.asset, p.network, p.status, p.confirmations,
                p.created_at, p.updated_at, p.flagged
         FROM payments p
         JOIN merchants m ON m.id = p.merchant_id
         WHERE p.id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await
/// One payment in the same shape as a [`transactions`] row, or `None` when no
/// payment has this id.
pub async fn payment(db: &PgPool, id: Uuid) -> Result<Option<AdminTransactionRow>, sqlx::Error> {
    let Some(payment) = payments::payment_by_id(db, id).await? else {
        return Ok(None);
    };
    // `payments.merchant_id` is a foreign key, so the merchant always exists.
    let merchant = users::merchant_by_id(db, payment.merchant_id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    Ok(Some(AdminTransactionRow {
        id: payment.id,
        merchant_id: payment.merchant_id,
        merchant_name: merchant.name,
        wallet_address: payment.wallet_address,
        tx_hash: payment.tx_hash,
        amount_stroops: payment.amount_stroops,
        asset: payment.asset,
        network: payment.network,
        status: payment.status.to_string(),
        confirmations: payment.confirmations,
        created_at: payment.created_at,
        updated_at: payment.updated_at,
        flagged: payment.flagged,
    }))
}

pub async fn withdrawals(
    db: &PgPool,
    limit: i64,
    cursor: Option<Cursor>,
) -> Result<Page<AdminWithdrawalRow>, sqlx::Error> {
    let rows = sqlx::query_as::<_, AdminWithdrawalRow>(
        "SELECT wd.id, wd.merchant_id, m.name AS merchant_name, wd.amount_stroops, wd.asset,
                wd.status, wd.provider, wd.provider_reference, wd.bank_code, wd.account_number,
                wd.failure_reason, wd.created_at, wd.updated_at
         FROM withdrawals wd
         JOIN merchants m ON m.id = wd.merchant_id
         WHERE ($1::timestamptz IS NULL OR (wd.created_at, wd.id) < ($1, $2::uuid))
         ORDER BY wd.created_at DESC, wd.id DESC
         LIMIT $3",
    )
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

pub async fn payment_requests(
    db: &PgPool,
    limit: i64,
    cursor: Option<Cursor>,
) -> Result<Page<AdminPaymentRequestRow>, sqlx::Error> {
    let rows = sqlx::query_as::<_, AdminPaymentRequestRow>(
        "SELECT pr.id, pr.merchant_id, m.name AS merchant_name, pr.amount_stroops, pr.asset,
                pr.memo,
                CASE WHEN pr.status = 'pending' AND pr.expires_at < now() THEN 'expired' ELSE pr.status END AS status,
                pr.payment_id, pr.expires_at, pr.created_at, pr.updated_at
         FROM payment_requests pr
         JOIN merchants m ON m.id = pr.merchant_id
         WHERE ($1::timestamptz IS NULL OR (pr.created_at, pr.id) < ($1, $2::uuid))
         ORDER BY pr.created_at DESC, pr.id DESC
         LIMIT $3",
    )
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    Ok(Page::new(rows, limit, |r| Cursor {
        created_at: r.created_at,
        id: r.id,
    }))
}

/// Suspend a merchant account. Returns the [`Merchant`] row, or `None` if no
/// merchant with `merchant_id` exists.
///
/// Idempotent: an already-suspended merchant is returned unchanged, keeping
/// the original `suspended_at`. The guard sits in the `WHERE` clause so
/// concurrent calls can't overwrite it, and so the `updated_at` trigger
/// doesn't fire for a no-op.
pub async fn suspend_merchant(
    db: &PgPool,
    merchant_id: Uuid,
) -> Result<Option<Merchant>, sqlx::Error> {
    let updated = sqlx::query_as::<_, Merchant>(
        "UPDATE merchants
            SET suspended_at = now()
          WHERE id = $1 AND suspended_at IS NULL
          RETURNING id, user_id, name, suspended_at, created_at, updated_at",
    )
    .bind(merchant_id)
    .fetch_optional(db)
    .await?;
    match updated {
        Some(merchant) => Ok(Some(merchant)),
        None => crate::services::users::merchant_by_id(db, merchant_id).await,
    }
}

/// Unsuspend (reinstate) a merchant account. Returns the [`Merchant`] row, or
/// `None` if no merchant with `merchant_id` exists. Idempotent: a merchant
/// that isn't suspended is returned unchanged.
pub async fn unsuspend_merchant(
    db: &PgPool,
    merchant_id: Uuid,
) -> Result<Option<Merchant>, sqlx::Error> {
    let updated = sqlx::query_as::<_, Merchant>(
        "UPDATE merchants
            SET suspended_at = NULL
          WHERE id = $1 AND suspended_at IS NOT NULL
          RETURNING id, user_id, name, suspended_at, created_at, updated_at",
    )
    .bind(merchant_id)
    .fetch_optional(db)
    .await?;
    match updated {
        Some(merchant) => Ok(Some(merchant)),
        None => crate::services::users::merchant_by_id(db, merchant_id).await,
    }
}

/// Admin operation: clear a user's account lockout immediately.
/// Returns `true` if the user was found and updated.
pub async fn unlock_user(db: &PgPool, user_id: Uuid) -> Result<bool, sqlx::Error> {
    crate::services::users::admin_unlock(db, user_id).await
}

/// A merchant whose webhook endpoint has failed `consecutive_failures` times
/// in a row (most recent deliveries first).
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct WebhookHealthRow {
    pub merchant_id: Uuid,
    pub merchant_name: String,
    pub webhook_url: Option<String>,
    pub consecutive_failures: i64,
    pub last_failure_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Webhook health check (#1484): list merchants whose most recent
/// `webhook_deliveries` rows are all `status = 'failed'` for at least
/// `threshold` consecutive attempts.
///
/// Implemented as a windowed scan over `webhook_deliveries` ordered by
/// `(merchant_id, created_at DESC)`: the leading run of failed rows per
/// merchant is counted and merchants whose run length reaches `threshold` are
/// returned. Index requirement: `(merchant_id, created_at DESC)` on
/// `webhook_deliveries` keeps the per-merchant scan cheap.
pub async fn webhook_health(
    db: &PgPool,
    threshold: i64,
) -> Result<Vec<WebhookHealthRow>, sqlx::Error> {
    sqlx::query_as::<_, WebhookHealthRow>(
        "WITH ranked AS (
             SELECT d.merchant_id, d.status, d.created_at,
                    row_number() OVER (
                        PARTITION BY d.merchant_id ORDER BY d.created_at DESC, d.id DESC
                    ) AS rn
               FROM webhook_deliveries d
         ),
         leading AS (
             SELECT merchant_id,
                    count(*) FILTER (WHERE status = 'failed') AS consecutive_failures,
                    max(created_at) FILTER (WHERE status = 'failed') AS last_failure_at
               FROM ranked
              WHERE rn <= (
                  SELECT coalesce(min(r2.rn), 0)
                    FROM ranked r2
                   WHERE r2.merchant_id = ranked.merchant_id
                     AND r2.status <> 'failed'
              ) - 1
                 OR NOT EXISTS (
                     SELECT 1 FROM ranked r3
                      WHERE r3.merchant_id = ranked.merchant_id
                        AND r3.status <> 'failed'
                 )
              GROUP BY merchant_id
         )
         SELECT l.merchant_id, m.name AS merchant_name, m.webhook_url,
                l.consecutive_failures, l.last_failure_at
           FROM leading l
           JOIN merchants m ON m.id = l.merchant_id
          WHERE l.consecutive_failures >= $1
          ORDER BY l.consecutive_failures DESC, l.merchant_id",
    )
    .bind(threshold)
    .fetch_all(db)
    .await
}

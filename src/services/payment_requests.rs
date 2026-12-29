use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::status::PaymentRequestStatus;
use crate::models::PaymentRequest;

const DEFAULT_EXPIRY_SECS: i64 = 15 * 60;
const MIN_EXPIRY_SECS: i64 = 60;
const MAX_EXPIRY_SECS: i64 = 24 * 60 * 60;

/// Retention window after which expired+cancelled rows are hard-deleted.
pub const HARD_DELETE_AFTER_DAYS: i64 = 30;

/// Stroops per kobo. cNGN has 2 decimal places on the Stellar network, so the
/// smallest representable unit is 1 kobo = 100,000 stroops (same as withdrawals).
pub const STROOPS_PER_KOBO: i64 = 100_000;

/// Random bytes per memo. 14 bytes hex-encode to 28 characters — the most a
/// Stellar `MEMO_TEXT` can carry — giving 112 bits of entropy.
///
/// Entropy analysis: by the birthday bound a collision becomes likely (~50%)
/// after roughly 2^(112/2) = 2^56 ≈ 7.2e16 memos. Even at one million payment
/// requests per day that is ~200 million years. The previous 8-byte memo
/// (64 bits) hit the same bound after only 2^32 ≈ 4.3e9 requests. 16 bytes
/// (32 hex chars) would overflow `MEMO_TEXT`, so 14 bytes is the ceiling; the
/// `memo` column is unbounded `TEXT`, so no migration is required.
const MEMO_BYTES: usize = 14;

/// Memo collisions are astronomically unlikely at 112 bits, but `memo` is
/// UNIQUE (migration 0004), so a collision is retried with a fresh memo
/// instead of failing the request.
const MEMO_ATTEMPTS: usize = 3;

/// Columns selected for a [`PaymentRequest`] row.
const PR_COLS: &str = "id, merchant_id, wallet_id, amount_stroops, asset, memo, status, payment_id,
                       expires_at, cancelled_at, created_at, updated_at, description, idempotency_key";

/// Columns selected for a [`PaymentRequestWithWallet`] row (`pr` joined to `w`).
const PR_WALLET_COLS: &str = "pr.id, pr.merchant_id, pr.wallet_id, pr.amount_stroops, pr.asset, pr.memo,
                              pr.status, pr.payment_id, pr.expires_at, pr.cancelled_at, pr.created_at,
                              pr.updated_at, pr.description, pr.idempotency_key, w.address, w.network";

/// Message returned for a zero or negative `amount_stroops`. Shared by the
/// service-layer [`PaymentRequestError::InvalidAmount`] and the API error
/// mapping so both layers report exactly the same text.
pub const AMOUNT_NOT_POSITIVE_MSG: &str = "amount_stroops must be greater than 0";

#[derive(Debug, thiserror::Error)]
pub enum PaymentRequestError {
    /// Structured validation failure: `amount_stroops <= 0`. Returned instead
    /// of panicking so callers that bypass the API layer (test helpers,
    /// background jobs) still get a recoverable error.
    #[error("{}", AMOUNT_NOT_POSITIVE_MSG)]
    InvalidAmount,
    #[error("amount_stroops must be a whole number of the asset's smallest unit (cNGN: {0} stroops per kobo)")]
    InvalidPrecision(i64),
    #[error("expires_in_secs must be between 60 and 86400")]
    InvalidExpiry,
    #[error("no wallet found for merchant on network {0}")]
    WalletNotFound(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Canonicalises an asset code so `native` and `XLM` compare equal. Horizon
/// reports the native asset as `XLM`, while payment requests may be created
/// with `native`; storing/querying a single canonical form keeps the two in
/// sync. Mirrors `same_asset()` in the blockchain worker.
pub fn normalise_asset(asset: &str) -> String {
    if asset.eq_ignore_ascii_case("native") {
        "XLM".to_string()
    } else {
        asset.to_string()
    }
}

/// Returns the smallest-unit size in stroops for an asset, or `None` when the
/// asset has no sub-stroop precision constraint (e.g. XLM, 7 decimal places).
fn smallest_unit_stroops(asset: &str) -> Option<i64> {
    match asset.to_ascii_uppercase().as_str() {
        "CNGN" => Some(STROOPS_PER_KOBO),
        _ => None,
    }
}

fn generate_memo() -> String {
    let mut bytes = [0u8; MEMO_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn is_memo_collision(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.is_unique_violation()
        && db.constraint().is_some_and(|c| c.contains("memo")))
}

/// Resolves the wallet a payment request should be routed to for a given
/// merchant and network. Merchants may hold multiple wallets (one per asset /
/// network), so we select the wallet matching the requested network rather than
/// blindly returning the newest wallet by `created_at`.
#[tracing::instrument(skip_all, err, fields(merchant_id = %merchant_id, network = %network))]
pub async fn wallet_by_merchant_and_network(
    db: &PgPool,
    merchant_id: Uuid,
    network: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id
           FROM wallets
          WHERE merchant_id = $1 AND network = $2
          ORDER BY created_at DESC
          LIMIT 1",
    )
    .bind(merchant_id)
    .bind(network)
    .fetch_optional(db)
    .await
}

/// A `pending` row whose expiry has passed is reported as `expired` at read
/// time, so a request going stale needs no background job to flip it.
/// Cancelled rows report as `cancelled` regardless of expiry. Lives in the
/// service layer so any caller (a webhook handler, a scheduled job) can use
/// it without importing from `api::payment_requests`.
///
/// `cancelled_at` is checked first: a request cancelled before its expiry
/// timestamp must report `cancelled`, not `pending`, until the expiry passes.
pub fn effective_status(
    status: PaymentRequestStatus,
    expires_at: DateTime<Utc>,
    cancelled_at: Option<DateTime<Utc>>,
) -> String {
    if cancelled_at.is_some() {
        return "cancelled".to_string();
    }
    if status == PaymentRequestStatus::Pending && expires_at < Utc::now() {
        "expired".to_string()
    } else {
        status.as_str().to_string()
    }
}

#[tracing::instrument(skip_all, err, fields(merchant_id = %merchant_id, wallet_id = %wallet_id, %asset))]
pub async fn create_payment_request(
    db: &PgPool,
    merchant_id: Uuid,
    wallet_id: Uuid,
    amount_stroops: i64,
    asset: String,
    expires_in_secs: Option<i64>,
    description: Option<String>,
) -> Result<PaymentRequest, PaymentRequestError> {
    create_payment_request_idempotent(
        db,
        merchant_id,
        wallet_id,
        amount_stroops,
        asset,
        expires_in_secs,
        description,
        None,
    )
    .await
}

/// Creates a payment request, optionally guarded by an idempotency key
/// (#1648, same contract as withdrawals).
///
/// When `idempotency_key` is `Some`, a retry that reuses the same key for the
/// same merchant returns the previously created request instead of minting a
/// second one (with a second memo and QR code) for the same order. The key is
/// persisted on the row, so the lookup survives restarts and concurrent
/// retries; the unique partial index from migration 0043 backs the insert.
pub async fn create_payment_request_idempotent(
    db: &PgPool,
    merchant_id: Uuid,
    wallet_id: Uuid,
    amount_stroops: i64,
    asset: String,
    expires_in_secs: Option<i64>,
    description: Option<String>,
    idempotency_key: Option<&str>,
) -> Result<PaymentRequest, PaymentRequestError> {
    if let Some(key) = idempotency_key {
        if let Some(existing) = find_by_idempotency_key(db, merchant_id, key).await? {
            return Ok(existing);
        }
    }
    // Enforced here, not only at the API layer: a zero or negative amount
    // would create a request that any deposit over-satisfies.
    if amount_stroops <= 0 {
        return Err(PaymentRequestError::InvalidAmount);
    }
    // Reject amounts that are not a whole number of the asset's smallest unit,
    // so the generated SEP-0007 URI carries an amount wallets can represent
    // exactly and the deposit worker can match it against a full-unit deposit.
    if let Some(unit) = smallest_unit_stroops(&asset) {
        if amount_stroops % unit != 0 {
            return Err(PaymentRequestError::InvalidPrecision(unit));
        }
    }
    // Rejected rather than clamped, so a caller never believes a request
    // lives longer (or shorter) than it really does.
    let ttl = expires_in_secs.unwrap_or(DEFAULT_EXPIRY_SECS);
    if !(MIN_EXPIRY_SECS..=MAX_EXPIRY_SECS).contains(&ttl) {
        return Err(PaymentRequestError::InvalidExpiry);
    }
    let expires_at = Utc::now() + Duration::seconds(ttl);

    // Store the canonical asset form so a request created with `native`
    // matches an incoming `XLM` deposit during payment-request matching.
    let asset = normalise_asset(&asset);

    let mut attempt = 1;
    loop {
        let memo = generate_memo();
        let result = sqlx::query_as::<_, PaymentRequest>(&format!(
            "INSERT INTO payment_requests (merchant_id, wallet_id, amount_stroops, asset, memo, expires_at, description, idempotency_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (merchant_id, idempotency_key) WHERE idempotency_key IS NOT NULL
             DO NOTHING
             RETURNING {PR_COLS}"
        ))
        .bind(merchant_id)
        .bind(wallet_id)
        .bind(amount_stroops)
        .bind(&asset)
        .bind(&memo)
        .bind(expires_at)
        .bind(&description)
        .bind(idempotency_key)
        .fetch_optional(db)
        .await;

        match result {
            Ok(Some(pr)) => return Ok(pr),
            // Zero rows can only mean the idempotency conflict fired (the
            // memo-retry path never reaches the database), i.e. a concurrent
            // retry with the same key won the race. Return its row.
            Ok(None) => {
                let key = idempotency_key
                    .expect("DO NOTHING only conflicts on the idempotency key");
                return find_by_idempotency_key(db, merchant_id, key)
                    .await?
                    .ok_or(PaymentRequestError::Database(sqlx::Error::RowNotFound));
            }
            Err(err) if is_memo_collision(&err) && attempt < MEMO_ATTEMPTS => {
                tracing::warn!(attempt, "payment request memo collision; regenerating");
                attempt += 1;
            }
            Err(err) => return Err(PaymentRequestError::from(err)),
        }
    }
}

/// The payment request a merchant previously created with this idempotency
/// key, if any. Unknown keys answer `None`, never an error.
pub async fn find_by_idempotency_key(
    db: &PgPool,
    merchant_id: Uuid,
    idempotency_key: &str,
) -> Result<Option<PaymentRequest>, sqlx::Error> {
    sqlx::query_as::<_, PaymentRequest>(&format!(
        "SELECT {PR_COLS}
           FROM payment_requests
          WHERE merchant_id = $1 AND idempotency_key = $2"
    ))
    .bind(merchant_id)
    .bind(idempotency_key)
    .fetch_optional(db)
    .await
}

/// Creates a payment request, routing it to the merchant's wallet that matches
/// the request's asset/network. This lets a merchant hold separate wallets per
/// asset (e.g. XLM and cNGN) and have each request use the correct one.
#[tracing::instrument(skip_all, err, fields(merchant_id = %merchant_id, %asset, network = %network))]
pub async fn create_payment_request_for_network(
    db: &PgPool,
    merchant_id: Uuid,
    amount_stroops: i64,
    asset: String,
    network: String,
    expires_in_secs: Option<i64>,
    description: Option<String>,
) -> Result<PaymentRequest, PaymentRequestError> {
    let wallet_id = wallet_by_merchant_and_network(db, merchant_id, &network)
        .await?
        .ok_or_else(|| PaymentRequestError::WalletNotFound(network.clone()))?;

    create_payment_request(
        db,
        merchant_id,
        wallet_id,
        amount_stroops,
        asset,
        expires_in_secs,
        description,
    )
    .await
}

/// A payment request joined with its wallet's address, so listing many doesn't
/// need a wallet lookup per row.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PaymentRequestWithWallet {
    /// See [`crate::models::PaymentRequest::idempotency_key`].
    pub idempotency_key: Option<String>,
    pub id: Uuid,
    pub merchant_id: Uuid,
    pub wallet_id: Uuid,
    pub amount_stroops: i64,
    pub asset: String,
    pub memo: String,
    pub status: PaymentRequestStatus,
    pub payment_id: Option<Uuid>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub cancelled_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub description: Option<String>,
    pub address: String,
    pub network: String,
}

/// Lists a merchant's payment requests, newest first. Cancelled (soft-deleted)
/// requests are hidden unless `include_cancelled` is set.
#[tracing::instrument(skip_all, err, fields(merchant_id = %merchant_id, limit))]
pub async fn payment_requests_by_merchant(
    db: &PgPool,
    merchant_id: Uuid,
    limit: i64,
    include_cancelled: bool,
) -> Result<Vec<PaymentRequestWithWallet>, sqlx::Error> {
    sqlx::query_as::<_, PaymentRequestWithWallet>(&format!(
        "SELECT {PR_WALLET_COLS}
           FROM payment_requests pr
           JOIN wallets w ON w.id = pr.wallet_id
          WHERE pr.merchant_id = $1
            AND ($3 OR pr.cancelled_at IS NULL)
          ORDER BY pr.created_at DESC
          LIMIT $2"
    ))
    .bind(merchant_id)
    .bind(limit)
    .bind(include_cancelled)
    .fetch_all(db)
    .await
}

/// Escapes `LIKE` wildcards (`%`, `_`) and the escape character itself so a
/// merchant-supplied search term is matched literally.
fn escape_like(term: &str) -> String {
    let mut escaped = String::with_capacity(term.len());
    for c in term.chars() {
        if matches!(c, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Keyset-paginated variant of [`payment_requests_by_merchant`]. Orders by
/// `(created_at, id)` DESC so concurrent inserts can't shift rows across
/// pages the way an OFFSET-based scan can. `status` filters on the status the
/// API reports (see [`effective_status`]), so `expired` and `cancelled` match
/// requests whose stored row still says `pending`.
/// requests whose stored row still says `pending`. `description` is a
/// case-insensitive prefix match (e.g. an order number), with `LIKE`
/// wildcards in the term matched literally.
#[allow(clippy::too_many_arguments)]
pub async fn payment_requests_by_merchant_cursor(
    db: &PgPool,
    merchant_id: Uuid,
    limit: i64,
    cursor: Option<crate::pagination::Cursor>,
    include_cancelled: bool,
    status: Option<&str>,
) -> Result<Vec<PaymentRequestWithWallet>, sqlx::Error> {
    description: Option<&str>,
) -> Result<Vec<PaymentRequestWithWallet>, sqlx::Error> {
    let description_pattern = description.map(|d| format!("{}%", escape_like(d)));
    sqlx::query_as::<_, PaymentRequestWithWallet>(&format!(
        "SELECT {PR_WALLET_COLS}
           FROM payment_requests pr
           JOIN wallets w ON w.id = pr.wallet_id
          WHERE pr.merchant_id = $1
            AND ($2 OR pr.cancelled_at IS NULL)
            AND ($3::timestamptz IS NULL OR (pr.created_at, pr.id) < ($3, $4::uuid))
            AND ($5::text IS NULL OR
                 CASE WHEN pr.cancelled_at IS NOT NULL THEN 'cancelled'
                      WHEN pr.status = 'pending' AND pr.expires_at < now() THEN 'expired'
                      ELSE pr.status END = $5)
          ORDER BY pr.created_at DESC, pr.id DESC
          LIMIT $6"
            AND ($6::text IS NULL OR pr.description ILIKE $6 ESCAPE '\\')
          ORDER BY pr.created_at DESC, pr.id DESC
          LIMIT $7"
    ))
    .bind(merchant_id)
    .bind(include_cancelled)
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(status)
    .bind(description_pattern)
    .bind(limit + 1)
    .fetch_all(db)
    .await
}

/// Cheap fingerprint of a merchant's payment requests, used to build the
/// `GET /payment-requests` ETag without loading or serialising any rows (see
/// `docs/proposals/1446-cheap-etag-payment-requests.md`).
///
/// * `max_updated_at` changes whenever a row is created or mutated (every
///   write path bumps `updated_at`).
/// * `max_cancelled_at` also catches a cancel, in case a write path forgets
///   to bump `updated_at`.
/// * `total` catches hard deletes by the cleanup job.
/// * `lapsed` counts pending rows whose expiry has passed: expiry is a
///   read-time state (see [`effective_status`]), so a request going stale
///   changes the response without touching the row.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ListFingerprint {
    pub max_updated_at: Option<DateTime<Utc>>,
    pub max_cancelled_at: Option<DateTime<Utc>>,
    pub total: i64,
    pub lapsed: i64,
}

#[tracing::instrument(skip_all, err, fields(merchant_id = %merchant_id))]
pub async fn list_fingerprint(
    db: &PgPool,
    merchant_id: Uuid,
) -> Result<ListFingerprint, sqlx::Error> {
    sqlx::query_as::<_, ListFingerprint>(
        "SELECT MAX(updated_at)   AS max_updated_at,
                MAX(cancelled_at) AS max_cancelled_at,
                COUNT(*)          AS total,
                COUNT(*) FILTER (WHERE status = 'pending'
                                   AND cancelled_at IS NULL
                                   AND expires_at < now()) AS lapsed
           FROM payment_requests
          WHERE merchant_id = $1",
    )
    .bind(merchant_id)
    .fetch_one(db)
    .await
}

#[tracing::instrument(skip_all, err, fields(payment_request_id = %id))]
pub async fn payment_request_by_id(
    db: &PgPool,
    id: Uuid,
) -> Result<Option<PaymentRequest>, sqlx::Error> {
    sqlx::query_as::<_, PaymentRequest>(&format!(
        "SELECT {PR_COLS} FROM payment_requests WHERE id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await
}

#[derive(Debug, thiserror::Error)]
pub enum ExpireError {
    #[error("payment request not found")]
    NotFound,
    #[error("only a pending payment request can be expired")]
    NotPending,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Ends a pending request now, merchant-scoped — e.g. the customer abandoned
/// the session and the merchant wants a fresh QR without waiting out the TTL.
/// Expiry stays a read-time state (see [`effective_status`]); this just moves
/// `expires_at` to now, so the row reads `expired` from here on and can no
/// longer be matched by a late deposit.
pub async fn expire(
    db: &PgPool,
    id: Uuid,
    merchant_id: Uuid,
) -> Result<PaymentRequest, ExpireError> {
    let updated = sqlx::query_as::<_, PaymentRequest>(&format!(
        "UPDATE payment_requests
            SET expires_at = now(), updated_at = now()
          WHERE id = $1 AND merchant_id = $2
            AND status = 'pending' AND expires_at > now() AND cancelled_at IS NULL
      RETURNING {PR_COLS}"
    ))
    .bind(id)
    .bind(merchant_id)
    .fetch_optional(db)
    .await?;
    if let Some(pr) = updated {
        return Ok(pr);
    }
    // Distinguish "not yours / missing" from "not pending" for the caller.
    match payment_request_by_id(db, id).await? {
        Some(pr) if pr.merchant_id == merchant_id => Err(ExpireError::NotPending),
        _ => Err(ExpireError::NotFound),
    }
}

/// Soft-delete: sets `cancelled_at` for a request owned by `merchant_id`.
/// Returns the updated row, or `None` if it does not exist / is not owned /
/// was already cancelled.
pub async fn cancel_payment_request(
    db: &PgPool,
    id: Uuid,
    merchant_id: Uuid,
) -> Result<Option<PaymentRequest>, sqlx::Error> {
    sqlx::query_as::<_, PaymentRequest>(&format!(
        "UPDATE payment_requests
            SET cancelled_at = now(), updated_at = now()
          WHERE id = $1
            AND merchant_id = $2
            AND cancelled_at IS NULL
      RETURNING {PR_COLS}"
    ))
    .bind(id)
    .bind(merchant_id)
    .fetch_optional(db)
    .await
}

/// Finds a pending payment request by wallet address and memo, matching the
/// asset in canonical form so a request stored as `native` still matches an
/// incoming `XLM` deposit (and vice versa).
pub async fn find_pending_by_wallet_and_memo(
    db: &PgPool,
    wallet_address: &str,
    memo: &str,
    asset: &str,
) -> Result<Option<PaymentRequest>, sqlx::Error> {
    let asset = normalise_asset(asset);
    sqlx::query_as::<_, PaymentRequest>(&format!(
        "SELECT {PR_COLS}
           FROM payment_requests pr
           JOIN wallets w ON w.id = pr.wallet_id
          WHERE w.address = $1
            AND pr.memo = $2
            AND (pr.asset = $3 OR (pr.asset = 'native' AND $3 = 'XLM'))
            AND pr.status = 'pending'
            AND pr.cancelled_at IS NULL
            AND pr.expires_at > now()
          LIMIT 1"
    ))
    .bind(wallet_address)
    .bind(memo)
    .bind(&asset)
    .fetch_optional(db)
    .await
}

/// Marks a pending request as paid and records the payment that fulfilled it.
pub async fn mark_paid(db: &PgPool, request_id: Uuid, payment_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE payment_requests
            SET status = 'paid', payment_id = $2, updated_at = now()
          WHERE id = $1 AND status = 'pending'",
    )
    .bind(request_id)
    .bind(payment_id)
    .execute(db)
    .await?;
    Ok(())
}
         

/* … truncated 6774 chars — edit only what you need near the top … */

#[cfg(test)]
mod amount_validation_tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;

    /// Amount validation runs before any query, so a lazy pool that never
    /// connects is enough to exercise it.
    fn lazy_pool() -> PgPool {
        PgPoolOptions::new()
            .connect_lazy("postgres://user:pass@localhost:5432/aframp")
            .expect("lazy pool")
    }

    async fn create_with_amount(
        amount_stroops: i64,
    ) -> Result<PaymentRequest, PaymentRequestError> {
        create_payment_request(
            &lazy_pool(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            amount_stroops,
            "XLM".to_string(),
            None,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn service_rejects_zero_amount() {
        let err = create_with_amount(0).await.expect_err("zero must be rejected");
        assert!(matches!(err, PaymentRequestError::InvalidAmount));
    }

    #[tokio::test]
    async fn service_rejects_negative_amount() {
        for amount in [-1, -10_000_000, i64::MIN] {
            let err = create_with_amount(amount)
                .await
                .expect_err("negative amount must be rejected");
            assert!(matches!(err, PaymentRequestError::InvalidAmount));
        }
    }

    #[test]
    fn invalid_amount_message_is_shared() {
        assert_eq!(
            PaymentRequestError::InvalidAmount.to_string(),
            AMOUNT_NOT_POSITIVE_MSG
        );
    }
}

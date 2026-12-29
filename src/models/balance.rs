use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Balance {
    pub merchant_id: Uuid,
    pub asset: String,
    pub available: i64,
    pub pending: i64,
    pub updated_at: DateTime<Utc>,
    /// When the most recent confirmed deposit for this asset was credited, or
    /// `None` if none has been. Unlike `updated_at`, withdrawals and other
    /// balance changes leave it alone. Always serialized (as `null` when
    /// unset) so clients can rely on the field being present.
    pub last_deposit_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct UpdateBalance {
    pub merchant_id: Uuid,
    pub asset: String,
    pub available_delta: i64,
    pub pending_delta: i64,
}

impl UpdateBalance {
    /// Delta for an already confirmed deposit: credits `available` by `amount`
    /// and leaves `pending` alone.
    ///
    /// Deposits still waiting for `STELLAR_MIN_CONFIRMATIONS` are held in
    /// `pending` and moved to `available` by
    /// `services::payments::promote_confirmed` instead.
    pub fn confirmed_deposit(merchant_id: Uuid, asset: impl Into<String>, amount: i64) -> Self {
        Self {
            merchant_id,
            asset: asset.into(),
            available_delta: amount,
            pending_delta: 0,
        }
    }
}

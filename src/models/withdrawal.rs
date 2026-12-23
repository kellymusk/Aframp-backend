use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;

use super::status::WithdrawalStatus;
use crate::validation::require_i64;

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Withdrawal {
    pub id: Uuid,
    pub merchant_id: Uuid,
    pub amount_stroops: i64,
    pub asset: String,
    pub status: WithdrawalStatus,
    pub provider: Option<String>,
    pub provider_reference: Option<String>,
    pub bank_code: Option<String>,
    /// Raw NUBAN account number. This is PII and must be masked (via
    /// `mask_account_number`) before being included in any API response or
    /// log output.
    pub account_number: Option<String>,
    pub destination_address: Option<String>,
    pub failure_reason: Option<String>,
    pub idempotency_key: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Parsed withdraw body. Built via [`Self::from_json`] so non-integer
/// `amount_stroops` yields a field-level `INVALID_PARAMETERS` error.
#[derive(Debug, Clone)]
pub struct CreateWithdrawalRequest {
    pub amount_stroops: i64,
    pub asset: Option<String>,
    #[serde(default)]
    pub bank_code: Option<String>,
    #[serde(default)]
    pub account_number: Option<String>,
    #[serde(default)]
    pub destination_address: Option<String>,
}

impl CreateWithdrawalRequest {
    pub fn from_json(body: &Value) -> Result<Self, (&'static str, &'static str)> {
        let amount_stroops =
            require_i64(body, "amount_stroops").map_err(|msg| ("amount_stroops", msg))?;
        let asset = match body.get("asset") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(("asset", "must be a string")),
        };
        let bank_code = match body.get("bank_code") {
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(("bank_code", "must be a string")),
            None => return Err(("bank_code", "is required")),
        };
        let account_number = match body.get("account_number") {
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(("account_number", "must be a string")),
            None => return Err(("account_number", "is required")),
        };
        Ok(Self {
            amount_stroops,
            asset,
            bank_code,
            account_number,
        })
    }
}

#[derive(Debug, Clone)]
pub struct NewWithdrawal {
    pub merchant_id: Uuid,
    pub amount_stroops: i64,
    pub asset: String,
    pub bank_code: Option<String>,
    pub account_number: Option<String>,
    pub destination_address: Option<String>,
}
    pub bank_code: String,
    pub account_number: String,
    pub idempotency_key: Option<String>,
}

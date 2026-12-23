pub mod mock;
pub mod paystack;

use async_trait::async_trait;

#[derive(Debug, Clone, serde::Serialize)]
pub struct PayoutRequest {
    pub bank_code: Option<String>,
    pub account_number: Option<String>,
    pub destination_address: Option<String>,
    /// Smallest currency unit for the payout rail (e.g. kobo for a Naira payout).
    pub amount: String,
    pub reference: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PayoutResult {
    pub provider: String,
    pub provider_reference: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayoutVerification {
    Completed {
        provider: String,
        provider_reference: String,
    },
    Processing {
        provider: String,
        provider_reference: String,
    },
    Pending {
        provider: String,
        provider_reference: String,
    },
    Failed {
        provider: String,
        provider_reference: Option<String>,
        reason: String,
    },
    NotFound,
}

#[async_trait]
pub trait PaymentProvider: Send + Sync {
    async fn create_payout(&self, req: &PayoutRequest) -> Result<PayoutResult, String>;

    async fn create_stellar_payout(&self, req: &PayoutRequest) -> Result<PayoutResult, String> {
        let _ = req;
        Err("stellar payouts are not supported by this provider".to_string())
    }
}
    /// Resolve a bank account to its registered holder name. A failure means
    /// the account could not be verified and no payout may be attempted.
    async fn resolve_account(
        &self,
        bank_code: &str,
        account_number: &str,
    ) -> Result<String, String>;

    /// Whether `signature` is the provider's valid signature over a webhook
    /// `body`. Lives on the provider so the signing key never leaves it.
    /// Providers that don't send webhooks reject every signature.
    fn verify_webhook_signature(&self, _body: &[u8], _signature: &str) -> bool {
        false
    }

    /// Look up the provider-side state of a payout by our reference, so
    /// withdrawals stuck in `pending` can be reconciled.
    async fn verify_payout(&self, reference: &str) -> Result<PayoutVerification, String>;
}

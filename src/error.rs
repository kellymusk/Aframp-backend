use axum::http::StatusCode;
use axum::Json;
use serde::{Serialize, Serializer};

/// Machine-readable error codes returned alongside the human `error` message.
/// Enum variants serialize as `SCREAMING_SNAKE_CASE`, e.g. `INSUFFICIENT_BALANCE`.
/// These are part of the public API contract — see API.md for the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    InvalidParameters,
    InvalidAmount,
    InsufficientBalance,
    UnsupportedAsset,
    PayoutFailed,
    AccountVerificationFailed,
    DailyLimitExceeded,
    EmailTaken,
    InvalidCredentials,
    UserNotFound,
    MerchantNotFound,
    WalletNotFound,
    PaymentNotFound,
    PaymentRequestNotFound,
    PaymentRequestNotCancellable,
    WithdrawalNotFound,
    TransactionNotFound,
    Forbidden,
    PhoneTaken,
    OtpInvalid,
    OtpExpired,
    OtpChallengeNotFound,
    OtpLocked,
    TooManyRequests,
    PayloadTooLarge,
    AccountLocked,
    ApiKeyLimitReached,
    InternalError,
}

impl Serialize for ErrorCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl ErrorCode {
    pub const fn as_str(&self) -> &'static str {
        match self {
            ErrorCode::InvalidParameters => "INVALID_PARAMETERS",
            ErrorCode::InvalidAmount => "INVALID_AMOUNT",
            ErrorCode::InsufficientBalance => "INSUFFICIENT_BALANCE",
            ErrorCode::UnsupportedAsset => "UNSUPPORTED_ASSET",
            ErrorCode::PayoutFailed => "PAYOUT_FAILED",
            ErrorCode::AccountVerificationFailed => "ACCOUNT_VERIFICATION_FAILED",
            ErrorCode::DailyLimitExceeded => "DAILY_LIMIT_EXCEEDED",
            ErrorCode::EmailTaken => "EMAIL_TAKEN",
            ErrorCode::InvalidCredentials => "INVALID_CREDENTIALS",
            ErrorCode::UserNotFound => "USER_NOT_FOUND",
            ErrorCode::MerchantNotFound => "MERCHANT_NOT_FOUND",
            ErrorCode::WalletNotFound => "WALLET_NOT_FOUND",
            ErrorCode::PaymentNotFound => "PAYMENT_NOT_FOUND",
            ErrorCode::PaymentRequestNotFound => "PAYMENT_REQUEST_NOT_FOUND",
            ErrorCode::PaymentRequestNotCancellable => "PAYMENT_REQUEST_NOT_CANCELLABLE",
            ErrorCode::WithdrawalNotFound => "WITHDRAWAL_NOT_FOUND",
            ErrorCode::TransactionNotFound => "TRANSACTION_NOT_FOUND",
            ErrorCode::Forbidden => "FORBIDDEN",
            ErrorCode::PhoneTaken => "PHONE_TAKEN",
            ErrorCode::OtpInvalid => "OTP_INVALID",
            ErrorCode::OtpExpired => "OTP_EXPIRED",
            ErrorCode::OtpChallengeNotFound => "OTP_CHALLENGE_NOT_FOUND",
            ErrorCode::OtpLocked => "OTP_LOCKED",
            ErrorCode::TooManyRequests => "TOO_MANY_REQUESTS",
            ErrorCode::PayloadTooLarge => "PAYLOAD_TOO_LARGE",
            ErrorCode::AccountLocked => "ACCOUNT_LOCKED",
            ErrorCode::ApiKeyLimitReached => "API_KEY_LIMIT_REACHED",
            ErrorCode::InternalError => "INTERNAL_ERROR",
        }
    }
}

#[derive(Serialize)]
pub struct ApiError {
    pub error: String,
    pub code: ErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Present on `423 Locked` responses: seconds remaining until the account
    /// may attempt login again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    /// The `X-Request-ID` for this request. Injected by the
    /// `inject_request_id` middleware so the client can quote it in a support
    /// ticket without digging through response headers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

pub type ApiResult<T> = Result<T, (StatusCode, Json<ApiError>)>;

pub fn bad_request(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::BAD_REQUEST, code, message)
}

/// Same as `bad_request`, but tags the error with the offending field name
/// so clients can map it back to a form input.
pub fn bad_request_field(field: &str, message: &str) -> (StatusCode, Json<ApiError>) {
    (
        StatusCode::BAD_REQUEST,
        Json(ApiError {
            error: message.into(),
            code: ErrorCode::InvalidParameters,
            field: Some(field.into()),
            retry_after_secs: None,
            request_id: None,
        }),
    )
}

pub fn conflict(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::CONFLICT, code, message)
}

pub fn not_found(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::NOT_FOUND, code, message)
}

pub fn unsupported_media_type(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::UNSUPPORTED_MEDIA_TYPE, code, message)
}

pub fn unauthorized(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::UNAUTHORIZED, code, message)
}

pub fn forbidden(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::FORBIDDEN, code, message)
}

pub fn bad_gateway(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::BAD_GATEWAY, code, message)
}

#[cfg(test)]
pub fn too_many_requests(code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    error(StatusCode::TOO_MANY_REQUESTS, code, message)
}

/// `423 Locked`: the account is temporarily locked (too many failed logins).
/// `retry_at` is when the lock expires.
pub fn locked(retry_at: chrono::DateTime<chrono::Utc>) -> (StatusCode, Json<ApiError>) {
    let remaining = (retry_at - chrono::Utc::now()).num_seconds().max(0);
    (
        StatusCode::LOCKED,
        Json(ApiError {
            error: "account temporarily locked due to too many failed login attempts".into(),
            code: ErrorCode::AccountLocked,
            field: None,
            retry_after_secs: Some(remaining as u64),
            request_id: None,
        }),
    )
}

pub fn internal<E: std::fmt::Display>(err: E) -> (StatusCode, Json<ApiError>) {
    tracing::error!(error = %err, "internal error");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        ErrorCode::InternalError,
        "internal server error",
    )
}

fn error(status: StatusCode, code: ErrorCode, message: &str) -> (StatusCode, Json<ApiError>) {
    (
        status,
        Json(ApiError {
            error: message.into(),
            code,
            field: None,
            retry_after_secs: None,
            request_id: None,
        }),
    )
}

// ---------------------------------------------------------------------------
// From impls for service errors — enables `?` in handlers instead of
// explicit `.map_err(map_*_error)` calls.
// ---------------------------------------------------------------------------

impl From<crate::services::users::UserError> for (StatusCode, Json<ApiError>) {
    fn from(err: crate::services::users::UserError) -> Self {
        use crate::services::users::UserError;
        match err {
            UserError::InvalidCredentials => {
                unauthorized(ErrorCode::InvalidCredentials, "invalid email or password")
            }
            UserError::AccountLocked { until } => locked(until),
            UserError::MerchantSuspended => forbidden(
                ErrorCode::Forbidden,
                "this merchant account has been suspended",
            ),
            UserError::Database(_) => internal(err),
        }
    }
}

impl From<crate::services::otp::OtpError> for (StatusCode, Json<ApiError>) {
    fn from(err: crate::services::otp::OtpError) -> Self {
        use crate::services::otp::OtpError;
        match err {
            OtpError::RateLimited { retry_after_secs } => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(ApiError {
                    error: "too many requests, please try again shortly".into(),
                    code: ErrorCode::TooManyRequests,
                    field: None,
                    retry_after_secs: Some(retry_after_secs),
                    request_id: None,
                }),
            ),
            OtpError::ChallengeNotFound => not_found(
                ErrorCode::OtpChallengeNotFound,
                "otp challenge not found or already used",
            ),
            OtpError::Expired => bad_request(ErrorCode::OtpExpired, "otp code has expired"),
            OtpError::Locked => bad_request(
                ErrorCode::OtpLocked,
                "too many incorrect attempts — request a new code",
            ),
            OtpError::InvalidCode => bad_request(ErrorCode::OtpInvalid, "incorrect code"),
            OtpError::EmailTaken => conflict(ErrorCode::EmailTaken, "email already registered"),
            OtpError::PhoneTaken => {
                conflict(ErrorCode::PhoneTaken, "phone number already registered")
            }
            OtpError::SendFailed(_) | OtpError::Database(_) => internal(err),
        }
    }
}

impl From<crate::services::withdrawals::WithdrawalError> for (StatusCode, Json<ApiError>) {
    fn from(err: crate::services::withdrawals::WithdrawalError) -> Self {
        use crate::services::withdrawals::WithdrawalError;
        match err {
            WithdrawalError::InsufficientBalance => bad_request(
                ErrorCode::InsufficientBalance,
                "insufficient available balance",
            ),
            WithdrawalError::UnsupportedAsset => bad_request(
                ErrorCode::UnsupportedAsset,
                "withdrawals are only supported for the cNGN asset",
            ),
            WithdrawalError::InvalidAmountPrecision => bad_request(
                ErrorCode::InvalidAmount,
                "amount_stroops must be a whole number of kobo",
            ),
            WithdrawalError::AccountVerificationFailed(msg) => bad_request(
                ErrorCode::AccountVerificationFailed,
                &format!("bank account could not be verified: {msg}"),
            ),
            WithdrawalError::DailyLimitExceeded => bad_request(
                ErrorCode::DailyLimitExceeded,
                "daily withdrawal limit exceeded",
            ),
            WithdrawalError::PayoutFailed(msg) => bad_gateway(ErrorCode::PayoutFailed, &msg),
            WithdrawalError::Database(e) => internal(e),
        }
    }
}

impl From<crate::services::payment_requests::PaymentRequestError> for (StatusCode, Json<ApiError>) {
    fn from(err: crate::services::payment_requests::PaymentRequestError) -> Self {
        use crate::services::payment_requests::PaymentRequestError;
        match err {
            // Same text as the service-layer error (its `Display`), tagged
            // with the field so clients can map it back to the form input.
            PaymentRequestError::InvalidAmount | PaymentRequestError::InvalidPrecision(_) => {
                let (status, Json(mut body)) =
                    bad_request(ErrorCode::InvalidAmount, &err.to_string());
                body.field = Some("amount_stroops".into());
                (status, Json(body))
            }
            PaymentRequestError::InvalidExpiry => {
                bad_request_field("expires_in_secs", "must be between 60 and 86400")
            }
            PaymentRequestError::WalletNotFound(network) => bad_request(
                ErrorCode::WalletNotFound,
                &format!("create a {network} wallet before generating payment requests"),
            ),
            PaymentRequestError::Database(e) => internal(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_amount_api_message_matches_service_error() {
        use crate::services::payment_requests::{PaymentRequestError, AMOUNT_NOT_POSITIVE_MSG};
        let service_msg = PaymentRequestError::InvalidAmount.to_string();
        let (status, Json(body)) =
            <(StatusCode, Json<ApiError>)>::from(PaymentRequestError::InvalidAmount);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body.error, service_msg);
        assert_eq!(body.error, AMOUNT_NOT_POSITIVE_MSG);
        assert_eq!(body.field.as_deref(), Some("amount_stroops"));
    }

    /// Serialize the JSON body of an error response to a pretty string for
    /// snapshotting. This captures the exact wire shape `{ error, code, field? }`
    /// so a refactor that renames fields or changes casing is caught.
    fn body_json(resp: &(StatusCode, Json<ApiError>)) -> String {
        serde_json::to_string_pretty(&resp.1 .0).expect("ApiError serializes")
    }

    fn assert_screaming_snake(code: &str) {
        assert!(
            !code.is_empty()
                && code
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
            "code `{code}` is not SCREAMING_SNAKE_CASE"
        );
    }

    #[test]
    fn snapshot_400_bad_request() {
        let resp = bad_request(ErrorCode::InvalidAmount, "amount must be positive");
        assert_eq!(resp.0, StatusCode::BAD_REQUEST);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_401_unauthorized() {
        let resp = unauthorized(ErrorCode::InvalidCredentials, "invalid credentials");
        assert_eq!(resp.0, StatusCode::UNAUTHORIZED);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_403_forbidden() {
        let resp = forbidden(ErrorCode::Forbidden, "not allowed");
        assert_eq!(resp.0, StatusCode::FORBIDDEN);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_404_not_found() {
        let resp = not_found(ErrorCode::UserNotFound, "user not found");
        assert_eq!(resp.0, StatusCode::NOT_FOUND);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_409_conflict() {
        let resp = conflict(ErrorCode::EmailTaken, "email already registered");
        assert_eq!(resp.0, StatusCode::CONFLICT);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_415_unsupported_media_type() {
        let resp = unsupported_media_type(ErrorCode::InvalidParameters, "unsupported content type");
        assert_eq!(resp.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_422_validation_error() {
        let resp = bad_request_field("email", "must be a valid email address");
        assert_eq!(resp.0, StatusCode::BAD_REQUEST);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_423_locked() {
        let retry_at = chrono::Utc::now() + chrono::Duration::seconds(60);
        let resp = locked(retry_at);
        assert_eq!(resp.0, StatusCode::LOCKED);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_429_too_many_requests() {
        let resp = too_many_requests(ErrorCode::TooManyRequests, "rate limit exceeded");
        assert_eq!(resp.0, StatusCode::TOO_MANY_REQUESTS);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[tokio::test]
    async fn snapshot_429_includes_retry_after_header() {
        use axum::body::Body;
        use axum::routing::get;
        use axum::Router;
        use tower::ServiceExt;

        async fn handler() -> (StatusCode, Json<ApiError>) {
            too_many_requests(ErrorCode::TooManyRequests, "rate limit exceeded")
        }

        let app = Router::new()
            .route("/limited", get(handler))
            .layer(axum::middleware::from_fn(
                crate::middleware::retry_after_header,
            ));

        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/limited")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("request succeeds");

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            Some("60")
        );

        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body collects");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("body is JSON");
        insta::assert_json_snapshot!(body);
    }

    #[test]
    fn snapshot_500_internal_error() {
        let resp = internal("database connection lost");
        assert_eq!(resp.0, StatusCode::INTERNAL_SERVER_ERROR);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn snapshot_502_bad_gateway() {
        let resp = bad_gateway(ErrorCode::PayoutFailed, "upstream provider unavailable");
        assert_eq!(resp.0, StatusCode::BAD_GATEWAY);
        insta::assert_snapshot!(body_json(&resp));
    }

    #[test]
    fn all_error_codes_are_screaming_snake_case() {
        let codes = [
            ErrorCode::InvalidParameters,
            ErrorCode::InvalidAmount,
            ErrorCode::InsufficientBalance,
            ErrorCode::UnsupportedAsset,
            ErrorCode::PayoutFailed,
            ErrorCode::AccountVerificationFailed,
            ErrorCode::DailyLimitExceeded,
            ErrorCode::EmailTaken,
            ErrorCode::InvalidCredentials,
            ErrorCode::UserNotFound,
            ErrorCode::MerchantNotFound,
            ErrorCode::WalletNotFound,
            ErrorCode::PaymentNotFound,
            ErrorCode::PaymentRequestNotFound,
            ErrorCode::PaymentRequestNotCancellable,
            ErrorCode::WithdrawalNotFound,
            ErrorCode::TransactionNotFound,
            ErrorCode::Forbidden,
            ErrorCode::PhoneTaken,
            ErrorCode::OtpInvalid,
            ErrorCode::OtpExpired,
            ErrorCode::OtpChallengeNotFound,
            ErrorCode::OtpLocked,
            ErrorCode::TooManyRequests,
            ErrorCode::AccountLocked,
            ErrorCode::ApiKeyLimitReached,
            ErrorCode::InternalError,
        ];
        for code in codes {
            assert_screaming_snake(code.as_str());
        }
    }

    #[test]
    fn field_only_present_in_validation_errors() {
        // Validation error carries the offending field.
        let validation = bad_request_field("email", "must be a valid email address");
        let json = serde_json::to_value(&validation.1 .0).unwrap();
        assert_eq!(json.get("field").and_then(|v| v.as_str()), Some("email"));

        // Non-validation errors omit `field` entirely.
        let plain = bad_request(ErrorCode::InvalidAmount, "amount must be positive");
        let json = serde_json::to_value(&plain.1 .0).unwrap();
        assert!(json.get("field").is_none());
    }
}

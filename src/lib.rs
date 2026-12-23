mod api;
pub mod auth;
pub mod blockchain;
pub mod client_ip;
mod config;
mod error;
mod etag;
pub mod metrics;
pub mod middleware;
pub mod models;
pub mod otp;
pub mod pagination;
pub mod payments;
pub mod rotate_key;
pub mod services;
pub mod validation;

pub use auth::cookie::{CookieConfig, SameSite};
pub use config::{
    AppConfig, Config, OtpProviderKind, SecretBytes, SecretString, DEFAULT_MAX_REQUEST_BODY_BYTES,
    REQUIRED_VARS, TERMII_REQUIRED_VARS,
};

use sqlx::{postgres::PgPoolOptions, PgPool};
use tokio::sync::broadcast;

/// Events broadcast to connected admin dashboard SSE clients.
#[derive(Clone, Debug)]
pub enum AdminEvent {
    NewPayment,
    NewWithdrawal,
    NewSignup,
    WithdrawalFailed,
}

impl AdminEvent {
    /// SSE event name emitted to clients.
    pub fn name(&self) -> &'static str {
        match self {
            AdminEvent::NewPayment => "new_payment",
            AdminEvent::NewWithdrawal => "new_withdrawal",
            AdminEvent::NewSignup => "new_signup",
            AdminEvent::WithdrawalFailed => "withdrawal_failed",
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub jwt_secret: SecretString,
    pub webhook_secret: SecretString,
    /// AES-256-GCM key used to encrypt wallet private keys at rest.
    ///
    /// Currently only consumed by `services::wallets::create_wallet` for
    /// *encryption*.  Decryption (needed to sign Stellar transactions) is not
    /// yet wired into any handler or the deposit worker — the worker only reads
    /// the public wallet address.
    ///
    /// TODO: wire `services::wallets::decrypt_secret` (audit-logged) into the settlement/sweep feature
    /// so the platform wallet can sign outbound transactions on behalf of a
    /// merchant.  See PRD §settlement-sweep.
    pub wallet_encryption_key: std::sync::Arc<SecretBytes<32>>,
    pub payment_provider: std::sync::Arc<dyn payments::PaymentProvider>,
    pub otp_provider: std::sync::Arc<dyn otp::OtpProvider>,
    pub otp_hmac_secret: SecretString,
    pub cookie: CookieConfig,
    pub admin_events: broadcast::Sender<AdminEvent>,
    /// Optional per-merchant cap on withdrawals per UTC day, in stroops.
    pub daily_withdrawal_limit_stroops: Option<i64>,
    /// cNGN issuer account (`CNGNX_ISSUER_ADDRESS`); cNGN payment requests
    /// only get a SEP-0007 URI when it is configured.
    pub cngn_issuer: Option<std::sync::Arc<String>>,
    /// Take the client IP from `X-Forwarded-For` (see [`client_ip::client_ip`]).
    pub trust_proxy_headers: bool,
    /// How many reverse proxies we run in front of the app
    /// (`TRUSTED_PROXY_COUNT`); only that many rightmost `X-Forwarded-For`
    /// entries are believed. Ignored unless `trust_proxy_headers` is set.
    pub trusted_proxy_count: usize,
    /// Let merchants register webhook URLs on localhost/private networks
    /// (`WEBHOOK_ALLOW_PRIVATE_TARGETS`; for tests and local development only).
    pub webhook_allow_private_targets: bool,
    /// Horizon base URL, probed by `GET /health/detailed`.
    pub stellar_horizon_url: std::sync::Arc<String>,
    /// Whether the service runs in production (`APP_ENV=production`).
    ///
    /// Drives security headers such as `Strict-Transport-Security`, which must
    /// only be emitted when the service is served over HTTPS.
    pub is_production: bool,
    /// Deposit sizes above which the deposit worker flags a payment for
    /// review (`MAX_SINGLE_DEPOSIT_STROOPS` / `MAX_HOURLY_DEPOSIT_STROOPS`).
    pub deposit_anomaly_thresholds: blockchain::worker::DepositAnomalyThresholds,
}

impl AppState {
    /// Broadcast an admin event to all connected SSE clients.
    ///
    /// Errors (e.g. no active subscribers) are intentionally ignored so that
    /// emitting an event never fails the originating request.
    pub fn emit_admin_event(&self, event: AdminEvent) {
        let _ = self.admin_events.send(event);
    }
}

pub async fn build_state(config: &AppConfig) -> Result<AppState, Box<dyn std::error::Error>> {
    let db = PgPoolOptions::new()
        .max_connections(config.database_max_connections)
        .min_connections(config.database_min_connections)
        .acquire_timeout(std::time::Duration::from_secs(
            config.database_acquire_timeout_secs.into(),
        ))
        .connect(&config.database_url)
        .await?;
    let wallet_encryption_key =
        blockchain::wallet_crypto::parse_key(config.wallet_encryption_key.as_str())?;
    let otp_provider: std::sync::Arc<dyn otp::OtpProvider> = match config.otp_provider {
        OtpProviderKind::Termii => std::sync::Arc::new(
            otp::termii::TermiiProvider::new(
                config
                    .termii_api_key
                    .as_ref()
                    .expect("TERMII_API_KEY is required when OTP_PROVIDER=termii")
                    .as_str()
                    .to_string(),
                config
                    .termii_sender_id
                    .clone()
                    .expect("TERMII_SENDER_ID is required when OTP_PROVIDER=termii"),
            )
            .with_webhook_secret(
                config
                    .termii_webhook_secret
                    .as_ref()
                    .map(|s| s.as_str().to_string()),
            ),
        ),
        OtpProviderKind::Mock => std::sync::Arc::new(otp::mock::MockOtpProvider),
    };
    let (admin_events, _) = broadcast::channel(256);
    // Periodically drop expired login rate-limit counters so the
    // `login_attempts` table cannot grow without bound.
    services::login_rate_limit::spawn_purge_task(db.clone());
    Ok(AppState {
        db,
        jwt_secret: config.jwt_secret.clone(),
        webhook_secret: config.webhook_secret.clone(),
        wallet_encryption_key: std::sync::Arc::new(SecretBytes::new(wallet_encryption_key)),
        // Hand the secret over as a `SecretString` rather than unwrapping it to
        // a bare `String`: the plaintext never exists as a loggable value
        // between the environment and `bearer_auth`.
        payment_provider: std::sync::Arc::new(payments::paystack::PaystackProvider::with_secret(
            config.paystack_secret_key.clone(),
        )),
        otp_provider,
        otp_hmac_secret: config.otp_hmac_secret.clone(),
        cookie: config.cookie,
        admin_events,
        daily_withdrawal_limit_stroops: config.daily_withdrawal_limit_stroops,
        cngn_issuer: config.cngn_issuer_address.clone().map(std::sync::Arc::new),
        trust_proxy_headers: config.trust_proxy_headers,
        trusted_proxy_count: config.trusted_proxy_count,
        webhook_allow_private_targets: config.webhook_allow_private_targets,
        stellar_horizon_url: std::sync::Arc::new(config.stellar_horizon_url.clone()),
        is_production: config.is_production(),
        deposit_anomaly_thresholds: blockchain::worker::DepositAnomalyThresholds {
            max_single_stroops: config.max_single_deposit_stroops,
            max_hourly_stroops: config.max_hourly_deposit_stroops,
        },
    })
}

/// Security headers applied to every response.
///
/// `Strict-Transport-Security` is only emitted in production: sending it from a
/// plain-HTTP development server would pin browsers to a scheme the server
/// cannot serve.
pub fn security_headers_layer(
    is_production: bool,
) -> axum::middleware::FromFnLayer<
    impl Fn(
            axum::extract::Request,
            axum::middleware::Next,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = axum::response::Response> + Send>,
        > + Clone
        + Send
        + 'static,
    (),
    axum::extract::Request,
> {
    axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| async move {
            let mut response = next.run(request).await;
            if is_production {
                response.headers_mut().insert(
                    axum::http::header::STRICT_TRANSPORT_SECURITY,
                    axum::http::HeaderValue::from_static(middleware::HSTS_VALUE),
                );
            }
            response
        },
    )
}

/// CORS policy for browser clients. Auth travels as an HttpOnly cookie, so
/// credentials are allowed and origins must be listed explicitly.
///
/// `Access-Control-Allow-Origin` echoes only an exact match from `origins`
/// (never `*`), and `Access-Control-Allow-Credentials: true` is sent only
/// when the request's `Origin` is one of them: a plain `allow_credentials(true)`
/// would attach it to every response, including those for unlisted origins.
/// See `docs/SECURITY.md` (CORS policy) and `tests/cors_preflight.rs`.
pub fn cors_layer(origins: Vec<axum::http::HeaderValue>) -> tower_http::cors::CorsLayer {
    use axum::http::{header, Method};
    let credential_origins = origins.clone();
    tower_http::cors::CorsLayer::new()
        .allow_origin(origins)
        .allow_credentials(tower_http::cors::AllowCredentials::predicate(
            move |origin: &axum::http::HeaderValue, _parts: &axum::http::request::Parts| {
                credential_origins.contains(origin)
            },
        ))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            // POST /withdraw retry safety.
            header::HeaderName::from_static("idempotency-key"),
            // ETag revalidation on the list endpoints.
            header::IF_NONE_MATCH,
        ])
        // Browser JS can only read these response headers if exposed.
        .expose_headers([
            header::ETAG,
            header::RETRY_AFTER,
            header::HeaderName::from_static("x-request-id"),
        ])
}

pub fn router(state: AppState) -> axum::Router {
    axum::Router::new()
        .route("/", axum::routing::get(|| async { "aframp" }))
        .route("/health", axum::routing::get(api::health::health))
        .route("/metrics", axum::routing::get(metrics::handler))
        .route(
            "/health/detailed",
            axum::routing::get(api::health::detailed),
        )
        .route("/signup", axum::routing::post(api::auth::signup))
        .route("/login", axum::routing::post(api::auth::login))
        .route("/verify-otp", axum::routing::post(api::auth::verify_otp))
        .route("/logout", axum::routing::post(api::auth::logout))
        .route(
            "/auth/change-password",
            axum::routing::post(api::auth::change_password),
        )
        .route("/verify-email", axum::routing::get(api::auth::verify_email))
        .route(
            "/verify-email/resend",
            axum::routing::post(api::auth::resend_email_verification),
        )
        .route("/auth/refresh", axum::routing::post(api::auth::refresh))
        .route(
            "/webhooks",
            axum::routing::post(api::merchant_webhooks::create).get(api::merchant_webhooks::list),
        )
        .route(
            "/webhooks/termii",
            axum::routing::post(api::webhooks::termii),
        )
        .route(
            "/webhooks/paystack",
            axum::routing::post(api::webhooks::paystack),
        )
        .route(
            "/me",
            axum::routing::get(api::me::get)
                .patch(api::me::update)
                .delete(api::me::delete),
        )
        .route(
            "/merchants/me",
            axum::routing::get(api::merchants::get).patch(api::merchants::update),
        )
        .route("/me/merchant", axum::routing::get(api::merchants::get_me_merchant))
        .route(
            "/merchants/me/email/confirm",
            axum::routing::post(api::merchants::confirm_email),
        )
        .route("/users/me", axum::routing::patch(api::me::update))
        .route("/wallet/create", axum::routing::post(api::wallets::create))
        .route("/wallet", axum::routing::get(api::wallets::get))
        .route("/balance", axum::routing::get(api::balances::get))
        .route(
            "/analytics/payments",
            axum::routing::get(api::analytics::payments),
        )
        .route(
            "/analytics/payments/summary",
            axum::routing::get(api::analytics::payments_summary),
        )
        .route("/transactions", axum::routing::get(api::transactions::list))
        .route(
            "/transactions/export",
            axum::routing::get(api::transactions::export),
        )
        .route(
            "/api-keys",
            axum::routing::post(api::api_keys::create).get(api::api_keys::list),
        )
        .route(
            "/api-keys/{id}",
            axum::routing::delete(api::api_keys::revoke),
        )
        .route("/withdraw", axum::routing::post(api::withdrawals::create))
        .route(
            "/withdrawal-fee",
            axum::routing::get(api::withdrawals::withdrawal_fee),
        )
        .route("/withdrawals", axum::routing::get(api::withdrawals::list))
        .route(
            "/withdrawals/{id}",
            axum::routing::get(api::withdrawals::get),
        )
        .route(
            "/withdrawals/verify-bank",
            axum::routing::get(api::withdrawals::verify_bank),
        )
        .route(
            "/payment-requests",
            axum::routing::post(api::payment_requests::create).get(api::payment_requests::list),
        )
        .route(
            "/payment-requests/{id}/expire",
            axum::routing::post(api::payment_requests::expire),
        )
        .route(
            "/payment-requests/{id}/qr",
            axum::routing::get(api::payment_requests::qr),
        )
        .route(
            "/payment-requests/{id}/status",
            axum::routing::get(api::payment_requests::status),
        )
        .route(
            "/payment-requests/{id}",
            axum::routing::get(api::payment_requests::get).delete(api::payment_requests::cancel),
        )
        .route(
            "/payment-requests/{id}/cancel",
            axum::routing::post(api::payment_requests::cancel),
        )
        .route("/admin", axum::routing::get(api::admin::dashboard))
        .route("/admin/overview", axum::routing::get(api::admin::overview))
        .route(
            "/admin/audit-log",
            axum::routing::get(api::admin::audit_log),
        )
        .route(
            "/admin/merchants",
            axum::routing::get(api::admin::merchants),
        )
        .route("/admin/users", axum::routing::get(api::admin::users))
        .route("/admin/users/{id}", axum::routing::get(api::admin::user))
        .route("/admin/wallets", axum::routing::get(api::admin::wallets))
        .route(
            "/admin/merchants/{id}/wallets",
            axum::routing::get(api::admin::merchant_wallets),
        )
        .route(
            "/admin/transactions",
            axum::routing::get(api::admin::transactions),
        )
        .route(
            "/admin/transactions/{id}",
            axum::routing::get(api::admin::transaction_by_id),
            "/admin/payments/{id}",
            axum::routing::get(api::admin::payment),
        )
        .route(
            "/admin/withdrawals",
            axum::routing::get(api::admin::withdrawals),
        )
        .route(
            "/admin/payment-requests",
            axum::routing::get(api::admin::payment_requests),
        )
        .route("/admin/events", axum::routing::get(api::admin::events))
        .route(
            "/admin/merchants/{id}/suspend",
            axum::routing::post(api::admin::suspend_merchant),
        )
        .route(
            "/admin/merchants/{id}/unsuspend",
            axum::routing::post(api::admin::unsuspend_merchant),
        )
        .route(
            "/admin/users/{id}/unlock",
            axum::routing::post(api::admin::unlock_user),
        )
        .route(
            "/admin/webhooks/health",
            axum::routing::get(api::admin::webhooks_health),
        )
        .with_state(state.clone())
        .layer(axum::middleware::from_fn(
            middleware::require_json_content_type,
        ))
        .layer(axum::middleware::from_fn(middleware::retry_after_header))
        // Outermost layer: every response, including errors and preflights,
        // carries the security headers.
        .layer(security_headers_layer(state.is_production))
        .layer(axum::middleware::from_fn(middleware::inject_request_id))
}

#[cfg(test)]
mod cors_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{header, Method, Request, StatusCode};
    use tower::ServiceExt;

    fn test_state() -> AppState {
        let db = PgPoolOptions::new()
            .connect_lazy("postgres://user:pass@localhost:5432/aframp")
            .expect("lazy pool");
        AppState {
            db,
            jwt_secret: SecretString::new("test-jwt-secret".to_string()),
            webhook_secret: SecretString::new("test-webhook-secret".to_string()),
            wallet_encryption_key: std::sync::Arc::new(SecretBytes::new([0u8; 32])),
            payment_provider: std::sync::Arc::new(payments::paystack::PaystackProvider::new(
                "test-paystack-key".to_string(),
            )),
            otp_provider: std::sync::Arc::new(otp::mock::MockOtpProvider),
            otp_hmac_secret: SecretString::new("test-otp-hmac-secret".to_string()),
            cookie: CookieConfig {
                secure: true,
                same_site: SameSite::Lax,
            },
            admin_events: broadcast::channel(16).0,
            daily_withdrawal_limit_stroops: None,
            cngn_issuer: None,
            trust_proxy_headers: false,
            trusted_proxy_count: 1,
            webhook_allow_private_targets: false,
            stellar_horizon_url: std::sync::Arc::new("http://127.0.0.1:9".to_string()),
            is_production: false,
            deposit_anomaly_thresholds: blockchain::worker::DepositAnomalyThresholds::default(),
        }
    }

    async fn preflight(method: Method) -> StatusCode {
        let app =
            router(test_state()).layer(cors_layer(vec![axum::http::HeaderValue::from_static(
                "https://app.aframp.com",
            )]));
        let request = Request::builder()
            .method(Method::OPTIONS)
            .uri("/me")
            .header(header::ORIGIN, "https://app.aframp.com")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, method.as_str())
            .body(Body::empty())
            .expect("request");
        app.oneshot(request).await.expect("response").status()
    }

    #[tokio::test]
    async fn cors_preflight_allows_patch() {
        let status = preflight(Method::PATCH).await;
        assert!(
            status.is_success(),
            "PATCH preflight should be allowed, got {status}"
        );
    }

    #[tokio::test]
    async fn cors_preflight_allows_delete() {
        let status = preflight(Method::DELETE).await;
        assert!(
            status.is_success(),
            "DELETE preflight should be allowed, got {status}"
        );
    }

    async fn get_root(is_production: bool) -> axum::response::Response {
        let mut state = test_state();
        state.is_production = is_production;
        let request = Request::builder()
            .method(Method::GET)
            .uri("/")
            .body(Body::empty())
            .expect("request");
        router(state).oneshot(request).await.expect("response")
    }

    #[tokio::test]
    async fn hsts_header_present_in_production() {
        let response = get_root(true).await;
        let value = response
            .headers()
            .get(header::STRICT_TRANSPORT_SECURITY)
            .expect("Strict-Transport-Security must be set in production");
        assert_eq!(value, "max-age=31536000; includeSubDomains");
    }

    #[tokio::test]
    async fn hsts_header_absent_outside_production() {
        let response = get_root(false).await;
        assert!(
            response
                .headers()
                .get(header::STRICT_TRANSPORT_SECURITY)
                .is_none(),
            "Strict-Transport-Security must not be set outside production"
        );
    }
}

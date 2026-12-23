//! Shared setup for the end-to-end flow tests in this directory
//! (`auth_flow.rs`, `wallet_flow.rs`, `payment_request_flow.rs`,
//! `withdrawal_flow.rs`).
//!
//! **Migrations, once per process.** [`state()`] runs `sqlx::migrate!()`
//! exactly once (guarded by [`MIGRATED`]/[`MIGRATION_LOCK`]) the first time
//! any test calls it, then hands out a pool to a database that already has
//! the full schema. Every test file in this crate shares one `cargo test`
//! process, so this only runs once per `cargo test` invocation, not once per
//! test.
//!
//! **No per-test isolation.** There is currently no schema-per-test,
//! transactional rollback, or truncation between tests: every test that
//! calls [`state()`] shares one physical database and its rows persist
//! across tests. That is why every helper that creates a merchant
//! ([`ensure_merchant`]) generates a fresh random email — tests avoid
//! collisions by never reusing identity, not by the database resetting
//! itself. A test that lists or counts rows scoped to something other than
//! its own freshly created merchant/wallet/etc. will observe leftovers from
//! every other test that has run against the same database.
//!
//! **Parallelism.** Rust runs test functions concurrently by default
//! (`cargo test -- --test-threads=N`). That is safe here specifically
//! *because* of the point above — tests only assert against data scoped to
//! identifiers they just created — but it means adding a test that queries
//! unscoped state (e.g. "assert exactly one payment exists") would be a race
//! against every other test in the suite, not a bug in the runner.
//!
//! **No teardown.** Nothing here deletes rows after a test runs. The target
//! database (`TEST_DATABASE_URL`) is treated as disposable and expected to
//! accumulate rows across runs; drop and recreate it if that accumulation
//! ever matters (e.g. before a run that asserts on total row counts).
//!
//! **No silent skip.** [`state()`] panics with an explanatory message when
//! `TEST_DATABASE_URL` is unset or unreachable, so a run without a database
//! fails loudly instead of reporting a false green.

// Each test binary only uses a subset of these helpers.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use aframp::blockchain::stellar::{BlockchainListener, DetectedDeposit};
use aframp::AppState;
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

/// A [`BlockchainListener`] that hands back a fixed, caller-supplied set of
/// deposits instead of polling Horizon — lets tests drive the worker's
/// detect/correlate logic with synthetic deposits.
pub struct MockBlockchainListener {
    pub deposits: Vec<DetectedDeposit>,
}

#[async_trait]
impl BlockchainListener for MockBlockchainListener {
    async fn fetch_deposits(&self, _addresses: &[String]) -> Result<Vec<DetectedDeposit>, String> {
        Ok(self.deposits.clone())
    }
}

static MIGRATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static MIGRATED: AtomicBool = AtomicBool::new(false);

/// Why the integration-test database couldn't be set up. Returned instead of
/// silently skipping, so a misconfigured run fails loudly rather than
/// reporting a false green.
#[derive(Debug)]
pub enum TestDbError {
    /// `TEST_DATABASE_URL` isn't set at all.
    MissingUrl,
    /// It's set, but the database couldn't be reached.
    Unreachable(sqlx::Error),
}

impl std::fmt::Display for TestDbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TestDbError::MissingUrl => write!(
                f,
                "TEST_DATABASE_URL is not set — integration tests need a dedicated Postgres \
                 database (see CONTRIBUTING.md, \"Running tests\")"
            ),
            TestDbError::Unreachable(err) => {
                write!(
                    f,
                    "TEST_DATABASE_URL is set but could not be reached: {err}"
                )
            }
        }
    }
}

/// Connects to `TEST_DATABASE_URL`, runs migrations once per test binary, and
/// builds an `AppState` wired to the mock providers. Returns an error rather
/// than `None` so callers can't mistake "no database" for "nothing to test".
pub async fn try_state() -> Result<AppState, TestDbError> {
    let url = std::env::var("TEST_DATABASE_URL").map_err(|_| TestDbError::MissingUrl)?;
    let db = PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .map_err(TestDbError::Unreachable)?;

    let _guard = MIGRATION_LOCK.lock().await;
    if !MIGRATED.swap(true, Ordering::SeqCst) {
        sqlx::migrate!().run(&db).await.expect("migrations failed");
    }
    drop(_guard);

    Ok(AppState {
        db,
        jwt_secret: aframp::SecretString::new("integration-test-secret".into()),
        webhook_secret: aframp::SecretString::new("integration-test-webhook".into()),
        wallet_encryption_key: Arc::new(aframp::SecretBytes::new([7u8; 32])),
        payment_provider: Arc::new(aframp::payments::mock::MockProvider),
        otp_provider: Arc::new(aframp::otp::mock::MockOtpProvider),
        otp_hmac_secret: aframp::SecretString::new("integration-test-otp-secret".into()),
        cookie: aframp::CookieConfig {
            secure: true,
            same_site: aframp::SameSite::Lax,
        },
        admin_events: tokio::sync::broadcast::channel(16).0,
        daily_withdrawal_limit_stroops: None,
        cngn_issuer: None,
        trust_proxy_headers: false,
        trusted_proxy_count: 1,
        // Webhook tests deliver to a local mock receiver.
        webhook_allow_private_targets: true,
        // Unreachable on purpose: tests never talk to a real Horizon.
        stellar_horizon_url: Arc::new("http://127.0.0.1:9".to_string()),
        is_production: false,
        deposit_anomaly_thresholds: Default::default(),
    })
}

/// [`try_state`], failing the calling test if the database isn't configured.
/// Integration tests never skip: a run without a database is a failed run.
pub async fn state() -> AppState {
    try_state().await.unwrap_or_else(|err| panic!("{err}"))
}

pub async fn send(
    app: Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, json, _) = send_with_response_headers(app, method, uri, token, body).await;
    (status, json)
}

/// Like [`send`], but also returns response headers (e.g. for Cache-Control checks).
pub async fn send_with_response_headers(
    app: Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    send_request(app, method, uri, token, body, &[]).await
}

/// Like [`send`], but adds extra request headers (e.g. `Idempotency-Key`).
pub async fn send_with_headers(
    app: Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let (status, json, _) = send_request(app, method, uri, token, body, headers).await;
    (status, json)
}

/// Like [`send_with_headers`], but also hands back the response headers.
pub async fn send_request_with_response_headers(
    app: Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value, axum::http::HeaderMap) {
    send_request(app, method, uri, token, body, headers).await
}

async fn send_request(
    app: Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let request = builder
        .header("content-type", "application/json")
        .body(match body {
            Some(json) => Body::from(serde_json::to_vec(&json).unwrap()),
            None => Body::empty(),
        })
        .unwrap();

    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json, headers)
}

/// Like [`send`], but authenticates with a `Cookie` header the way a browser
/// does and hands back the response's `Set-Cookie` values.
pub async fn send_with_cookie(
    app: Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, Vec<String>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let request = builder
        .header("content-type", "application/json")
        .body(match body {
            Some(json) => Body::from(serde_json::to_vec(&json).unwrap()),
            None => Body::empty(),
        })
        .unwrap();

    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let set_cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_string)
        .collect();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json, set_cookie)
}

/// Signs up, pulls the OTP the mock provider "sent" back out, and verifies
/// it — the full round trip, since signup alone no longer returns a
/// session. Every caller of `ensure_merchant` keeps working unchanged.
pub async fn ensure_merchant(app: &Router, seed: &str) -> (String, String) {
    let unique = uuid::Uuid::new_v4();
    let email = format!("{seed}+{}@example.com", unique.simple());
    // A fresh, all-digits local number per call — collision-free across the
    // whole test suite the same way the email's uuid suffix already is.
    let local_digits = (unique.as_u128() as u64) % 10_000_000_000;
    let phone_number = format!("0{local_digits:010}");
    let normalized_phone = format!("+234{:010}", local_digits);

    let (status, json) = send(
        app.clone(),
        "POST",
        "/signup",
        None,
        Some(serde_json::json!({
            "email": email,
            "password": "Password123!",
            "name": "Test Merchant",
            "phone_number": phone_number,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "signup failed: {json}");
    let challenge_id = json["challenge_id"]
        .as_str()
        .expect("signup should return a challenge_id")
        .to_string();

    let message = aframp::otp::mock::last_message_for(&normalized_phone)
        .expect("mock otp provider should have recorded a message for this phone");
    let code = extract_otp_code(&message);

    let (status, json) = send(
        app.clone(),
        "POST",
        "/verify-otp",
        None,
        Some(serde_json::json!({ "challenge_id": challenge_id, "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "verify-otp failed: {json}");
    (
        json["token"].as_str().unwrap().to_string(),
        json["merchant_id"].as_str().unwrap().to_string(),
    )
}

/// Inserts (or resets) a real balance row for `merchant_id`/`asset`, so
/// withdrawal tests can start from a known, non-zero available balance
/// without going through the deposit-detection path.
pub async fn seed_balance(db: &sqlx::PgPool, merchant_id: &str, asset: &str, available: i64) {
    sqlx::query(
        "INSERT INTO balances (merchant_id, asset, available, pending) \
         VALUES ($1::uuid, $2, $3, 0) \
         ON CONFLICT (merchant_id, asset) DO UPDATE \
         SET available = EXCLUDED.available, pending = 0",
    )
    .bind(merchant_id)
    .bind(asset)
    .bind(available)
    .execute(db)
    .await
    .expect("seeding balance failed");
}

/// Reads back the `available` column for `merchant_id`/`asset`, returning 0
/// when no row exists yet.
pub async fn available_balance(db: &sqlx::PgPool, merchant_id: &str, asset: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT available FROM balances WHERE merchant_id = $1::uuid AND asset = $2",
    )
    .bind(merchant_id)
    .bind(asset)
    .fetch_optional(db)
    .await
    .expect("reading balance failed")
    .unwrap_or(0)
}

/// Pulls the 6-digit code out of a mock-provider message body, ignoring
/// surrounding punctuation (e.g. the trailing period after the code).
pub fn extract_otp_code(message: &str) -> String {
    message
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_ascii_digit()))
        .find(|word| word.len() == 6 && word.chars().all(|c| c.is_ascii_digit()))
        .expect("message should contain a 6-digit code")
        .to_string()
}

/// Substrings that must never appear in any API response body. `password_hash`
/// is the serialized field name; `argon2` is the hashing algorithm prefix that
/// would leak if a hash were ever embedded in a response.
pub const SENSITIVE_MARKERS: [&str; 2] = ["password_hash", "argon2"];

/// Authenticated `GET` endpoints that return user-scoped data. New endpoints
/// should be added here so [`assert_authenticated_endpoints_clean`] covers them.
pub const AUTHENTICATED_GET_ENDPOINTS: [&str; 8] = [
    "/me",
    "/merchants/me",
    "/wallet",
    "/balance",
    "/transactions",
    "/payment-requests",
    "/withdrawals",
    "/analytics/payments",
];

/// Panics if `body` contains any of [`SENSITIVE_MARKERS`]; `context` names the
/// request in the failure message.
pub fn assert_no_sensitive_fields(body: &str, context: &str) {
    for marker in SENSITIVE_MARKERS {
        assert!(
            !body.contains(marker),
            "{context} leaked sensitive marker {marker:?}: {body}"
        );
    }
}

/// Panics if the serialized form of `value` contains any sensitive marker.
pub fn assert_no_sensitive_fields_json(value: &serde_json::Value, context: &str) {
    assert_no_sensitive_fields(&value.to_string(), context);
}

/// Calls every endpoint in [`AUTHENTICATED_GET_ENDPOINTS`] with `token` and
/// asserts each succeeds without leaking sensitive fields. A wallet is created
/// first so `GET /wallet` has something to return.
pub async fn assert_authenticated_endpoints_clean(app: &Router, token: &str) {
    let (status, json) = send(app.clone(), "POST", "/wallet/create", Some(token), None).await;
    assert!(
        status.is_success(),
        "wallet create returned {status}: {json}"
    );
    for uri in AUTHENTICATED_GET_ENDPOINTS {
        let (status, json) = send(app.clone(), "GET", uri, Some(token), None).await;
        assert!(status.is_success(), "GET {uri} returned {status}: {json}");
        assert_no_sensitive_fields_json(&json, &format!("GET {uri}"));
    }
}

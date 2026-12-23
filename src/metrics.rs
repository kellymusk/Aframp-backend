//! Minimal Prometheus metrics, rendered in the text exposition format at
//! `GET /metrics`. Plain atomic counters keep this dependency-free.
//! See `docs/proposals/1584-metrics-endpoint.md`.

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};

static DEPOSIT_POLL_DURATION_MS_SUM: AtomicU64 = AtomicU64::new(0);
static DEPOSIT_POLL_COUNT: AtomicU64 = AtomicU64::new(0);
static DEPOSITS_PROCESSED: AtomicU64 = AtomicU64::new(0);
static WITHDRAWAL_FAILURES: AtomicU64 = AtomicU64::new(0);
static OTP_SEND_FAILURES: AtomicU64 = AtomicU64::new(0);
static WEBHOOK_DELIVERIES_SUCCESS: AtomicU64 = AtomicU64::new(0);
static WEBHOOK_DELIVERIES_FAILED: AtomicU64 = AtomicU64::new(0);

/// Records one deposit poll cycle (successful or not).
pub fn observe_deposit_poll(duration_ms: u64) {
    DEPOSIT_POLL_DURATION_MS_SUM.fetch_add(duration_ms, Ordering::Relaxed);
    DEPOSIT_POLL_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// A newly recorded deposit was processed successfully.
pub fn inc_deposits_processed() {
    DEPOSITS_PROCESSED.fetch_add(1, Ordering::Relaxed);
}

/// A withdrawal moved to `failed`.
pub fn inc_withdrawal_failures() {
    WITHDRAWAL_FAILURES.fetch_add(1, Ordering::Relaxed);
}

/// An OTP SMS could not be delivered (after retries).
pub fn inc_otp_send_failures() {
    OTP_SEND_FAILURES.fetch_add(1, Ordering::Relaxed);
}

/// Records the outcome of one merchant webhook delivery attempt.
pub fn record_webhook_delivery(success: bool) {
    if success {
        WEBHOOK_DELIVERIES_SUCCESS.fetch_add(1, Ordering::Relaxed);
    } else {
        WEBHOOK_DELIVERIES_FAILED.fetch_add(1, Ordering::Relaxed);
    }
}

fn get(c: &AtomicU64) -> u64 {
    c.load(Ordering::Relaxed)
}

/// Renders all metrics in the Prometheus text format.
pub fn render() -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# HELP aframp_deposit_poll_duration_ms Duration of deposit poll cycles in milliseconds.");
    let _ = writeln!(out, "# TYPE aframp_deposit_poll_duration_ms summary");
    let _ = writeln!(out, "aframp_deposit_poll_duration_ms_sum {}", get(&DEPOSIT_POLL_DURATION_MS_SUM));
    let _ = writeln!(out, "aframp_deposit_poll_duration_ms_count {}", get(&DEPOSIT_POLL_COUNT));
    let _ = writeln!(out, "# HELP aframp_deposits_processed_total Newly recorded deposits processed.");
    let _ = writeln!(out, "# TYPE aframp_deposits_processed_total counter");
    let _ = writeln!(out, "aframp_deposits_processed_total {}", get(&DEPOSITS_PROCESSED));
    let _ = writeln!(out, "# HELP aframp_withdrawal_failures_total Withdrawals marked failed.");
    let _ = writeln!(out, "# TYPE aframp_withdrawal_failures_total counter");
    let _ = writeln!(out, "aframp_withdrawal_failures_total {}", get(&WITHDRAWAL_FAILURES));
    let _ = writeln!(out, "# HELP aframp_otp_send_failures_total OTP SMS sends that failed.");
    let _ = writeln!(out, "# TYPE aframp_otp_send_failures_total counter");
    let _ = writeln!(out, "aframp_otp_send_failures_total {}", get(&OTP_SEND_FAILURES));
    let _ = writeln!(out, "# HELP aframp_webhook_deliveries_total Merchant webhook delivery attempts by outcome.");
    let _ = writeln!(out, "# TYPE aframp_webhook_deliveries_total counter");
    let _ = writeln!(out, "aframp_webhook_deliveries_total{{outcome=\"success\"}} {}", get(&WEBHOOK_DELIVERIES_SUCCESS));
    let _ = writeln!(out, "aframp_webhook_deliveries_total{{outcome=\"failed\"}} {}", get(&WEBHOOK_DELIVERIES_FAILED));
    out
}

/// `GET /metrics` handler.
pub async fn handler() -> impl axum::response::IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        render(),
    )
}

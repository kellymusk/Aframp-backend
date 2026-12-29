//! Outbound webhooks: merchants register URLs, and events such as
//! `payment.confirmed` are POSTed to each of them, signed with
//! HMAC-SHA256 over the raw body using `WEBHOOK_SECRET`, and retried with
//! exponential backoff with jitter. Every delivery is recorded in `webhook_deliveries`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::Payment;

/// Header carrying the hex HMAC-SHA256 of the request body.
pub const SIGNATURE_HEADER: &str = "x-aframp-signature";
/// Header carrying the event type, e.g. `payment.confirmed`.
pub const EVENT_HEADER: &str = "x-aframp-event";
pub const PAYMENT_CONFIRMED: &str = "payment.confirmed";

/// Default page size for `GET /webhooks` when no `limit` is supplied.
pub const DEFAULT_LIST_LIMIT: i64 = 50;
/// Upper bound on `limit` for `GET /webhooks`.
pub const MAX_LIST_LIMIT: i64 = 100;

/// Number of consecutive failed deliveries after which a merchant's webhook
/// is considered unhealthy and surfaced by [`unhealthy_webhooks`] /
/// `GET /admin/webhooks/health`. A merchant whose endpoint has been
/// unreachable for this many attempts in a row is missing events such as
/// `payment.confirmed` and needs operator attention.
pub const UNHEALTHY_FAILURE_THRESHOLD: i64 = 5;

/// A merchant webhook whose most recent deliveries have all failed.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct UnhealthyWebhook {
    pub merchant_id: Uuid,
    pub url: String,
    /// How many of the most recent deliveries failed in a row (capped at the
    /// number of rows inspected, see [`UNHEALTHY_FAILURE_THRESHOLD`]).
    pub consecutive_failures: i64,
    pub last_failure_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct MerchantWebhook {
    pub id: Uuid,
    pub merchant_id: Uuid,
    pub url: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum RegisterWebhookError {
    #[error("url must be an absolute http or https URL")]
    InvalidUrl,
    #[error("url must point at a public address, not localhost or a private network")]
    PrivateTarget,
    #[error("this webhook URL is already registered")]
    AlreadyRegistered,
    #[error(transparent)]
    Database(sqlx::Error),
}

/// How many times a delivery is attempted and how long to wait between
/// attempts: `base_delay`, then doubling (1s, 2s, 4s, 8s by default), never
/// more than `max_delay`, then spread by +/-[`JITTER_FRACTION`].
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
    /// Cap on the doubled wait, applied before jitter, so a long
    /// `max_attempts` cannot produce multi-hour gaps. A wait is therefore at
    /// most `max_delay * (1 + JITTER_FRACTION)`.
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(60),
        }
    }
}

/// Each retry wait is scaled by a random factor in
/// `[1 - JITTER_FRACTION, 1 + JITTER_FRACTION]`, so deliveries that failed
/// together (a downstream outage) do not all retry at the same instant when
/// the merchant's endpoint recovers.
pub const JITTER_FRACTION: f64 = 0.25;

impl RetryPolicy {
    /// The wait before retry number `retry` (1 = the wait after the first
    /// failed attempt) before jitter: `base_delay * 2^(retry - 1)`, capped at
    /// `max_delay`.
    pub fn nominal_delay(&self, retry: u32) -> Duration {
        let factor = 2u32.saturating_pow(retry.saturating_sub(1));
        self.base_delay.saturating_mul(factor).min(self.max_delay)
    }

    /// [`nominal_delay`](Self::nominal_delay) with jitter applied.
    pub fn jittered_delay(&self, retry: u32, rng: &mut impl rand::Rng) -> Duration {
        jitter(self.nominal_delay(retry), rng)
    }
}

/// Scales `delay` by a uniformly random factor within +/-[`JITTER_FRACTION`].
pub fn jitter(delay: Duration, rng: &mut impl rand::Rng) -> Duration {
    let factor = rng.gen_range((1.0 - JITTER_FRACTION)..=(1.0 + JITTER_FRACTION));
    Duration::try_from_secs_f64(delay.as_secs_f64() * factor).unwrap_or(delay)
}

/// Whether `ip` is reachable on the public internet. Webhook URLs are
/// merchant-supplied and the backend POSTs to them, so loopback, private,
/// link-local (cloud metadata), CGNAT and similar ranges are refused.
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b)) // 100.64.0.0/10 CGNAT
                || (a == 198 && (18..20).contains(&b))) // 198.18.0.0/15 benchmarking
        }
        IpAddr::V6(v6) => {
            // Normalize IPv4-mapped (`::ffff:a.b.c.d`) and IPv4-compatible
            // (`::a.b.c.d`) forms to their IPv4 representation so link-local
            // metadata addresses like `::ffff:169.254.169.254` are blocked.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            if let Some(v4) = v6.to_ipv4() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (first & 0xffc0) == 0xfe80) // fe80::/10 link-local
        }
    }
}

/// DNS resolver for webhook delivery that only ever returns public addresses,
/// so a hostname can't be pointed (or re-pointed) at an internal service
/// after registration.
///
/// # DNS rebinding
///
/// A merchant can register a hostname whose A record is public at
/// registration time, then re-point it at an internal address (e.g.
/// `169.254.169.254` or `10.0.0.5`) before delivery — classic DNS rebinding.
/// This resolver re-checks every address it returns against [`is_public_ip`],
/// so a rebound record is rejected at connect time. The remaining risk is a
/// pooled connection that was resolved while the record was still public and
/// is reused for a later delivery without a fresh lookup; [`delivery_client`]
/// disables idle connection reuse so each attempt re-resolves the hostname.
///
/// Mitigations in place:
/// - redirects are not followed ([`reqwest::redirect::Policy::none`]), so a
///   public host can't 30x the request to an internal one;
/// - a 10s request timeout bounds each attempt;
/// - idle connections are not pooled, forcing a fresh DNS lookup per attempt.
pub struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| is_public_ip(addr.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(
                    format!("{} does not resolve to a public address", name.as_str()).into(),
                );
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Maximum number of response body bytes read from a merchant webhook
/// endpoint. A malicious endpoint could otherwise stream an arbitrarily large
/// body (up to the request timeout), consuming memory proportional to the
/// number of concurrent deliveries. Bodies larger than this are aborted.
pub const MAX_RESPONSE_BODY_BYTES: usize = 1_048_576;

/// Error returned when a webhook response body exceeds
/// [`MAX_RESPONSE_BODY_BYTES`].
#[derive(Debug, thiserror::Error)]
#[error("webhook response body exceeded the {MAX_RESPONSE_BODY_BYTES} byte limit")]
pub struct ResponseBodyTooLarge;

/// Reads a webhook response body, streaming chunks and aborting as soon as
/// the accumulated size exceeds [`MAX_RESPONSE_BODY_BYTES`].
pub async fn read_capped_body(
    mut response: reqwest::Response,
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BODY_BYTES {
            return Err(Box::new(ResponseBodyTooLarge));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// HTTP client for delivering merchant webhooks: public addresses only, and
/// redirects are not followed (a redirect could point anywhere).
///
/// Idle connections are not pooled (`pool_max_idle_per_host(0)`) so every
/// delivery attempt performs a fresh DNS lookup through [`PublicOnlyResolver`]
/// instead of reusing a socket resolved before a DNS-rebinding change.
///
/// Response bodies are capped at [`MAX_RESPONSE_BODY_BYTES`] (1 MiB): callers
/// must consume the response through [`read_capped_body`], which streams
/// chunks and aborts once the limit is exceeded, so a hostile endpoint cannot
/// exhaust memory by streaming a huge body.
pub fn delivery_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .connection_verbose(false)
        .dns_resolver(std::sync::Arc::new(PublicOnlyResolver))
        .build()
        .expect("failed to build webhook HTTP client")
}

/// Registers `url` for the merchant. Unless `allow_private_targets` (tests,
/// local development), the URL must not name localhost or a non-public IP.
/// Hostnames are checked again at delivery by [`PublicOnlyResolver`].
///
/// # Uniqueness scope (#1647)
///
/// Uniqueness is **per merchant** — `UNIQUE (merchant_id, url)` — not global,
/// so two different merchants may register the same URL (e.g. two shops on
/// one shared-hosting platform whose webhook path is the same). This is
/// deliberate: independent merchants must not be able to block each other from
/// registering their own endpoint. Events are dispatched per merchant to that
/// merchant's registered rows only, so a shared URL receives each merchant's
/// own `payment.confirmed` events. If two merchants do register the same URL,
/// a warning is logged so operators can spot the cross-merchant leak risk: a
/// compromised shared endpoint would then receive both merchants' event
/// bodies. Merchants should always use merchant-specific URLs (see API.md).
pub async fn register(
    db: &PgPool,
    merchant_id: Uuid,
    url: &str,
    allow_private_targets: bool,
) -> Result<MerchantWebhook, RegisterWebhookError> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| RegisterWebhookError::InvalidUrl)?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return Err(RegisterWebhookError::InvalidUrl);
    }
    if !allow_private_targets {
        // `host_str` keeps IPv6 brackets; strip them before parsing. This
        // covers both plain IPv4 literals (`169.254.169.254`) and IPv6
        // literals including IPv4-mapped forms (`[::ffff:169.254.169.254]`).
        let host = parsed
            .host_str()
            .unwrap_or_default()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let private = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => !is_public_ip(ip),
            Err(_) => {
                let d = host.trim_end_matches('.').to_ascii_lowercase();
                d == "localhost"
                    || d.ends_with(".localhost")
                    || d.ends_with(".internal")
                    || d.ends_with(".local")
            }
        };
        if private {
            return Err(RegisterWebhookError::PrivateTarget);
        }
    }

    // #1647: the unique constraint is (merchant_id, url), so the same URL can
    // be registered by several merchants. That is intentional (see the
    // doc comment), but it deserves a warning: a shared endpoint receives each
    // registering merchant's events, which is a leak surface if that endpoint
    // is ever compromised.
    let normalized = parsed.as_str();
    let shared: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM merchant_webhooks
          WHERE url = $1 AND merchant_id <> $2",
    )
    .bind(normalized)
    .bind(merchant_id)
    .fetch_one(db)
    .await
    .map_err(RegisterWebhookError::Database)?;
    if shared > 0 {
        tracing::warn!(
            url = normalized,
            merchants = shared,
            "webhook URL is already registered by another merchant; \
             recommend merchant-specific webhook URLs (see API.md)"
        );
    }

    sqlx::query_as::<_, MerchantWebhook>(
        "INSERT INTO merchant_webhooks (merchant_id, url) VALUES ($1, $2)
         RETURNING id, merchant_id, url, created_at",
    )
    .bind(merchant_id)
    .bind(normalized)
    .fetch_one(db)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db_err) if db_err.is_unique_violation() => {
            RegisterWebhookError::AlreadyRegistered
        }
        _ => RegisterWebhookError::Database(e),
    })
}

/// Lists a merchant's webhooks with keyset (cursor) pagination.
///
/// Results are ordered by `(created_at, id)` ascending. `cursor` is the
/// `(created_at, id)` of the last item from the previous page, decoded by the
/// caller from the opaque `next_cursor` token; when supplied, only rows
/// strictly after that item are returned. The cursor values are bound
/// directly, as the withdrawals and payments cursors do, so no per-page
/// subquery is needed to look the cursor row up again; the comparison is
/// served by `idx_merchant_webhooks_merchant_cursor`.
///
/// Because the cursor carries its own `(created_at, id)` rather than
/// referencing a row, pagination stays stable even if rows are inserted (or
/// the cursor row deleted) between pages.
///
/// `limit` is clamped to `1..=MAX_LIST_LIMIT`, defaulting to
/// `DEFAULT_LIST_LIMIT`. Up to `limit + 1` rows are returned so the caller can
/// tell whether another page exists.
pub async fn list(
    db: &PgPool,
    merchant_id: Uuid,
    cursor: Option<(DateTime<Utc>, Uuid)>,
    limit: Option<i64>,
) -> Result<Vec<MerchantWebhook>, sqlx::Error> {
    let limit = limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    sqlx::query_as::<_, MerchantWebhook>(
        "SELECT id, merchant_id, url, created_at FROM merchant_webhooks
          WHERE merchant_id = $1
            AND ($2::timestamptz IS NULL OR (created_at, id) > ($2, $3))
          ORDER BY created_at, id
          LIMIT $4",
    )
    .bind(merchant_id)
    .bind(cursor.map(|(created_at, _)| created_at))
    .bind(cursor.map(|(_, id)| id))
    .bind(limit + 1)
    .fetch_all(db)
    .await
}

/// Lists merchant webhooks that are currently unhealthy: their most recent
/// `threshold` deliveries (defaulting to [`UNHEALTHY_FAILURE_THRESHOLD`]) are
/// all `status = 'failed'`.
///
/// For each registered webhook the deliveries are ranked newest-first; a
/// webhook is unhealthy when it has at least `threshold` deliveries and every
/// one of the newest `threshold` rows failed. `consecutive_failures` reports
/// how many of those newest rows failed (i.e. `threshold` for a match), and
/// `last_failure_at` is the timestamp of the most recent failed delivery.
/// Results are ordered by most recent failure first.
pub async fn unhealthy_webhooks(
    db: &PgPool,
    threshold: Option<i64>,
) -> Result<Vec<UnhealthyWebhook>, sqlx::Error> {
    let threshold = threshold
        .unwrap_or(UNHEALTHY_FAILURE_THRESHOLD)
        .max(1);
    sqlx::query_as::<_, UnhealthyWebhook>(
        "WITH ranked AS (
            SELECT d.webhook_id,
                   d.status,
                   d.created_at,
                   ROW_NUMBER() OVER (
                       PARTITION BY d.webhook_id
                       ORDER BY d.created_at DESC, d.id DESC
                   ) AS rn
              FROM webhook_deliveries d
         ),
         recent AS (
            SELECT webhook_id,
                   COUNT(*) AS inspected,
                   COUNT(*) FILTER (WHERE status = 'failed') AS failures,
                   MAX(created_at) FILTER (WHERE status = 'failed') AS last_failure_at
              FROM ranked
             WHERE rn <= $1
             GROUP BY webhook_id
         )
         SELECT w.merchant_id,
                w.url,
                r.failures AS consecutive_failures,
                r.last_failure_at
           FROM recent r
           JOIN merchant_webhooks w ON w.id = r.webhook_id
          WHERE r.inspected >= $1
            AND r.failures = r.inspected
            AND r.last_failure_at IS NOT NULL
          ORDER BY r.last_failure_at DESC",
    )
    .bind(threshold)
    .fetch_all(db)
    .await
}

/// Every webhook a merchant registered, unpaginated — event dispatch must
/// reach all of them, unlike the paginated [`list`] behind the API.
async fn all_for_merchant(
    db: &PgPool,
    merchant_id: Uuid,
) -> Result<Vec<MerchantWebhook>, sqlx::Error> {
    sqlx::query_as::<_, MerchantWebhook>(
        "SELECT id, merchant_id, url, created_at FROM merchant_webhooks
          WHERE merchant_id = $1
          ORDER BY created_at, id",
    )
    .bind(merchant_id)
    .fetch_all(db)
    .await
#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    #[test]
    fn is_public_ip_blocks_metadata_ipv4_literal() {
        let ip: IpAddr = "169.254.169.254".parse().unwrap();
        assert!(!is_public_ip(ip));
    }

    #[test]
    fn is_public_ip_blocks_ipv4_mapped_metadata_literal() {
        let ip: IpAddr = "::ffff:169.254.169.254".parse().unwrap();
        assert!(!is_public_ip(ip));
    }

    #[test]
    fn is_public_ip_blocks_ipv4_mapped_private_literals() {
        for s in ["::ffff:10.0.0.5", "::ffff:127.0.0.1", "::ffff:192.168.1.1"] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!is_public_ip(ip), "{s} should be non-public");
        }
    }

    #[test]
    fn is_public_ip_allows_public_addresses() {
        for s in ["8.8.8.8", "1.1.1.1", "::ffff:8.8.8.8"] {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_public_ip(ip), "{s} should be public");
        }
    }

    #[test]
    fn register_rejects_metadata_ipv4_literal() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // No database is touched: validation must fail before any query.
            let db = sqlx::PgPool::connect_lazy("postgres://localhost/none").unwrap();
            let err = register(
                &db,
                Uuid::nil(),
                "http://169.254.169.254/latest/meta-data/",
                false,
            )
            .await
            .unwrap_err();
            assert!(matches!(err, RegisterWebhookError::PrivateTarget));
        });
    }

    #[test]
    fn register_rejects_ipv4_mapped_metadata_literal() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let db = sqlx::PgPool::connect_lazy("postgres://localhost/none").unwrap();
            let err = register(
                &db,
                Uuid::nil(),
                "http://[::ffff:169.254.169.254]/latest/meta-data/",
                false,
            )
            .await
            .unwrap_err();
            assert!(matches!(err, RegisterWebhookError::PrivateTarget));
        });
    }
}

/// Hex HMAC-SHA256 of `body` keyed with `secret` — what receivers recompute
/// to verify [`SIGNATURE_HEADER`].
pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// The `payment.confirmed` event body.
pub fn payment_confirmed_payload(payment: &Payment) -> serde_json::Value {
    serde_json::json!({
        "type": PAYMENT_CONFIRMED,
        "created_at": Utc::now(),
        "data": {
            "payment_id": payment.id,
            "merchant_id": payment.merchant_id,
            "wallet_address": payment.wallet_address,
            "tx_hash": payment.tx_hash,
            "amount_stroops": payment.amount_stroops,
            "asset": payment.asset,
            "network": payment.network,
        },
    })
}

/// Stable identity for one logical outbound event. Payment IDs are preferred
/// so a worker retry cannot create a second delivery; the body digest keeps
/// non-payment event types deterministic without storing sensitive payloads.
pub fn delivery_event_id(event_type: &str, payload: &serde_json::Value) -> String {
    if let Some(payment_id) = payload.pointer("/data/payment_id").and_then(|v| v.as_str()) {
        return format!("{event_type}:{payment_id}");
    }
    let mut digest = Sha256::new();
    digest.update(payload.to_string().as_bytes());
    format!("{event_type}:{}", hex::encode(digest.finalize()))
}

/// Record a delivery for every webhook the merchant registered and deliver
/// each one in the background. Returns the delivery ids.
pub async fn dispatch(
    db: &PgPool,
    http: &reqwest::Client,
    secret: &str,
    merchant_id: Uuid,
    event_type: &str,
    payload: &serde_json::Value,
    policy: RetryPolicy,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let body = payload.to_string();
    let event_id = delivery_event_id(event_type, payload);
    let mut ids = Vec::new();
    for webhook in all_for_merchant(db, merchant_id).await? {
        let delivery_id: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO webhook_deliveries (webhook_id, event_type, event_id, payload)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (webhook_id, event_type, event_id)
             WHERE event_id IS NOT NULL DO NOTHING
             RETURNING id",
        )
        .bind(webhook.id)
        .bind(event_type)
        .bind(&event_id)
        .bind(&body)
        .fetch_optional(db)
        .await?;
        let Some(delivery_id) = delivery_id else {
            tracing::debug!(webhook_id = %webhook.id, %event_type, %event_id, "duplicate webhook delivery suppressed");
            continue;
        };
        ids.push(delivery_id);

        let (db, http, secret, event_type, body) = (
            db.clone(),
            http.clone(),
            secret.to_string(),
            event_type.to_string(),
            body.clone(),
        );
        tokio::spawn(async move {
            deliver(
                &db,
                &http,
                &secret,
                delivery_id,
                &webhook.url,
                &event_type,
                &body,
                policy,
            )
            .await;
        });
    }
    Ok(ids)
}

/// POST `body` to `url` until it gets a 2xx or `policy.max_attempts` is
/// reached, updating the delivery row after every attempt.
///
/// # Persistence (#1447 / #1649)
///
/// Retries are not only in-process: before waiting for the next attempt, a
/// row is written to `webhook_retry_queue` carrying the payload, the attempt
/// number and a backoff-scheduled `next_retry_at`. The row is deleted once the
/// delivery resolves (`delivered` or `failed`). A process restart therefore
/// loses nothing: [`drain_retry_queue`] — run by
/// [`spawn_webhook_retry_worker`] in the server and callable directly — picks
/// up the queued attempts and finishes them.
#[allow(clippy::too_many_arguments)]
pub async fn deliver(
    db: &PgPool,
    http: &reqwest::Client,
    secret: &str,
    delivery_id: Uuid,
    url: &str,
    event_type: &str,
    body: &str,
    policy: RetryPolicy,
) {
    let signature = sign(secret, body.as_bytes());

    for attempt in 1..=policy.max_attempts {
        let error = attempt_once(http, &signature, url, event_type, body).await;
        let resolved =
            record_attempt(db, delivery_id, attempt, error.as_deref(), &policy).await;

        match error {
            None => {
                tracing::info!(%delivery_id, url, event_type, attempt, "webhook delivered");
                clear_retry(db, delivery_id).await;
                return;
            }
            Some(err) => {
                tracing::warn!(%delivery_id, url, event_type, attempt, error = %err, "webhook delivery attempt failed");
                if resolved.is_final() {
                    clear_retry(db, delivery_id).await;
                    return;
                }
                // Durable intent to retry: survives a restart or crash that
                // would otherwise drop this pending attempt.
                if let Err(e) = enqueue_retry(db, delivery_id, event_type, body, attempt, delay)
                    .await
                {
                    tracing::warn!(error = %e, %delivery_id, "failed to persist webhook retry");
                if attempt < policy.max_attempts {
                    // Drawn in its own statement: `ThreadRng` is not `Send`
                    // and must not be held across the `.await` below.
                    let wait = policy.jittered_delay(attempt, &mut rand::thread_rng());
                    tokio::time::sleep(wait).await;
                }
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
        }
    }
}

/// One queued retry row, joined with the URL it must be POSTed to.
#[derive(Debug, sqlx::FromRow)]
struct QueuedRetry {
    delivery_id: Uuid,
    event_type: String,
    payload: String,
    attempt: i32,
    url: String,
}

/// The outcome of recording an attempt: either more attempts are owed, or the
/// delivery has resolved and its retry row must be removed.
enum AttemptOutcome {
    Pending,
    Final,
}

impl AttemptOutcome {
    fn is_final(&self) -> bool {
        matches!(self, AttemptOutcome::Final)
    }
}

/// Backoff before attempt `attempt + 1`: `base_delay` doubled per attempt
/// already spent (1s, 2s, 4s, 8s by default).
fn backoff_after(policy: RetryPolicy, attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(16);
    policy.base_delay.saturating_mul(1u32 << shift)
}

/// POSTs the signed body once and classifies the result: `None` on 2xx,
/// otherwise the error to record.
async fn attempt_once(
    http: &reqwest::Client,
    signature: &str,
    url: &str,
    event_type: &str,
    body: &str,
) -> Option<String> {
    let result = http
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(SIGNATURE_HEADER, signature)
        .header(EVENT_HEADER, event_type)
        .body(body.to_string())
        .send()
        .await;
    match result {
        Ok(resp) if resp.status().is_success() => None,
        Ok(resp) => Some(format!("HTTP {}", resp.status())),
        Err(e) => Some(e.to_string()),
    }
}

/// Writes the attempt to `webhook_deliveries` and reports whether the
/// delivery is done (`Final`) or still owes retries (`Pending`).
async fn record_attempt(
    db: &PgPool,
    delivery_id: Uuid,
    attempt: u32,
    error: Option<&str>,
    policy: &RetryPolicy,
) -> AttemptOutcome {
    let status = match (error, attempt == policy.max_attempts) {
        (None, _) => "delivered",
        (Some(_), true) => "failed",
        (Some(_), false) => "pending",
    };
    if let Err(e) = sqlx::query(
        "UPDATE webhook_deliveries
            SET status = $2, attempts = $3, last_error = $4, updated_at = now()
          WHERE id = $1",
    )
    .bind(delivery_id)
    .bind(status)
    .bind(attempt as i32)
    .bind(error)
    .execute(db)
    .await
    {
        tracing::warn!(error = %e, %delivery_id, "failed to record webhook delivery attempt");
    }
    match status {
        "delivered" | "failed" => AttemptOutcome::Final,
        _ => AttemptOutcome::Pending,
    }
}

/// Removes any queued retry for a resolved delivery.
async fn clear_retry(db: &PgPool, delivery_id: Uuid) {
    if let Err(e) = sqlx::query("DELETE FROM webhook_retry_queue WHERE delivery_id = $1")
        .bind(delivery_id)
        .execute(db)
        .await
    {
        tracing::warn!(error = %e, %delivery_id, "failed to clear webhook retry queue row");
    }
}

/// Persists one pending retry for `delivery_id`, scheduled `delay` from now.
async fn enqueue_retry(
    db: &PgPool,
    delivery_id: Uuid,
    event_type: &str,
    body: &str,
    attempt: u32,
    delay: Duration,
) -> Result<(), sqlx::Error> {
    let webhook_id: Uuid =
        sqlx::query_scalar("SELECT webhook_id FROM webhook_deliveries WHERE id = $1")
            .bind(delivery_id)
            .fetch_one(db)
            .await?;
    let next_retry_at =
        chrono::Utc::now() + chrono::Duration::from_std(delay).unwrap_or_default();
    sqlx::query(
        "INSERT INTO webhook_retry_queue
             (webhook_id, delivery_id, event_type, payload, attempt, next_retry_at)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (delivery_id) DO UPDATE
            SET attempt = EXCLUDED.attempt,
                next_retry_at = EXCLUDED.next_retry_at",
    )
    .bind(webhook_id)
    .bind(delivery_id)
    .bind(event_type)
    .bind(body)
    .bind(attempt as i32)
    .bind(next_retry_at)
    .execute(db)
    .await?;
    Ok(())
}

/// Drains due rows from `webhook_retry_queue`: each one gets a single
/// delivery attempt and is either resolved (row deleted, delivery marked) or
/// rescheduled with exponential backoff. Runs in-process after
/// [`dispatch`] as well as from the background worker, so a process restart
/// that leaves queued retries behind loses no events.
///
/// Returns how many queued retries were attempted this pass.
pub async fn drain_retry_queue(
    db: &PgPool,
    http: &reqwest::Client,
    secret: &str,
    policy: RetryPolicy,
    batch: i64,
) -> Result<usize, sqlx::Error> {
    // Claim the oldest due rows atomically (FOR UPDATE SKIP LOCKED keeps
    // concurrent drains from double-delivering), then join each to the URL it
    // must reach.
    let rows = sqlx::query_as::<_, QueuedRetry>(
        "WITH due AS (
            SELECT id FROM webhook_retry_queue
             WHERE next_retry_at <= now()
             ORDER BY next_retry_at, id
             LIMIT $1
             FOR UPDATE SKIP LOCKED
         ), taken AS (
            DELETE FROM webhook_retry_queue WHERE id IN (SELECT id FROM due)
            RETURNING delivery_id, event_type, payload, attempt
         )
         SELECT t.delivery_id, t.event_type, t.payload, t.attempt, w.url
           FROM taken t
           JOIN webhook_deliveries d ON d.id = t.delivery_id
           JOIN merchant_webhooks w ON w.id = d.webhook_id",
    )
    .bind(batch)
    .fetch_all(db)
    .await?;

    let mut attempted = 0;
    for row in rows {
        attempted += 1;
        let signature = sign(secret, row.payload.as_bytes());
        let attempt = row.attempt.max(1) as u32 + 1;
        let error = attempt_once(http, &signature, &row.url, &row.event_type, &row.payload).await;

        if error.is_none() {
            record_attempt(db, row.delivery_id, attempt, None, &policy).await;
            clear_retry(db, row.delivery_id).await;
            tracing::info!(delivery_id = %row.delivery_id, attempt, "queued webhook retry delivered");
            continue;
        }

        if attempt >= policy.max_attempts {
            record_attempt(db, row.delivery_id, attempt, error.as_deref(), &policy).await;
            clear_retry(db, row.delivery_id).await;
            continue;
        }

        // Still failing: put the row back, scheduled one backoff step later.
        let next_retry_at = chrono::Utc::now()
            + chrono::Duration::from_std(backoff_after(policy, attempt)).unwrap_or_default();
        sqlx::query(
            "INSERT INTO webhook_retry_queue
                 (webhook_id, delivery_id, event_type, payload, attempt, next_retry_at)
             VALUES ((SELECT webhook_id FROM webhook_deliveries WHERE id = $1),
                     $1, $2, $3, $4, $5)",
        )
        .bind(row.delivery_id)
        .bind(&row.event_type)
        .bind(&row.payload)
        .bind(attempt as i32)
        .bind(next_retry_at)
        .execute(db)
        .await?;
        record_attempt(db, row.delivery_id, attempt, error.as_deref(), &policy).await;
        tracing::warn!(delivery_id = %row.delivery_id, attempt, "queued webhook retry failed again");
    }
    Ok(attempted)
}

/// Background worker that drains [`drain_retry_queue`] once per interval, so
/// retries persisted before a restart are completed by the new process.
/// Intended for `main.rs`; tests call [`drain_retry_queue`] directly.
pub fn spawn_webhook_retry_worker(db: PgPool, http: reqwest::Client, secret: String) {
    tokio::spawn(async move {
        let policy = RetryPolicy::default();
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match drain_retry_queue(&db, &http, &secret, policy, 50).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(retried = n, "webhook retry queue drained"),
                Err(e) => tracing::warn!(error = %e, "webhook retry queue drain failed"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::is_public_ip;

    #[test]
    fn private_and_internal_addresses_are_not_public() {
        for ip in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} must be refused");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} is public");
        }
    }
}
#[cfg(test)]
mod response_cap_tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    /// Spawns a minimal HTTP server that streams `total_bytes` of body data
    /// and returns its address.
    async fn spawn_streaming_server(total_bytes: usize) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {total_bytes}\r\n\r\n"
            );
            let _ = socket.write_all(header.as_bytes()).await;
            let chunk = vec![b'a'; 64 * 1024];
            let mut sent = 0;
            while sent < total_bytes {
                let n = chunk.len().min(total_bytes - sent);
                if socket.write_all(&chunk[..n]).await.is_err() {
                    break;
                }
                sent += n;
            }
            let _ = socket.shutdown().await;
        });
        addr
    }

    #[tokio::test]
    async fn delivery_client_rejects_oversized_response_body() {
        let addr = spawn_streaming_server(MAX_RESPONSE_BODY_BYTES + 512 * 1024).await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let response = client
            .get(format!("http://{addr}/"))
            .send()
            .await
            .unwrap();
        let err = read_capped_body(response).await.unwrap_err();
        assert!(err.downcast_ref::<ResponseBodyTooLarge>().is_some());
    }

    #[tokio::test]
    async fn delivery_client_accepts_small_response_body() {
        let addr = spawn_streaming_server(1024).await;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        let response = client
            .get(format!("http://{addr}/"))
            .send()
            .await
            .unwrap();
        let body = read_capped_body(response).await.unwrap();
        assert_eq!(body.len(), 1024);
    }
}

/* … truncated 1265 chars — edit only what you need near the top … */

#[cfg(test)]
mod retry_jitter_tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    fn policy() -> RetryPolicy {
        RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(60),
        }
    }

    #[test]
    fn nominal_delay_doubles_from_the_base() {
        let secs: Vec<u64> = (1..=4).map(|n| policy().nominal_delay(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8]);
    }

    #[test]
    fn nominal_delay_is_capped_at_max_delay() {
        let capped = RetryPolicy {
            max_delay: Duration::from_secs(5),
            ..policy()
        };
        let secs: Vec<u64> = (1..=6).map(|n| capped.nominal_delay(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 5, 5, 5]);
    }

    #[test]
    fn nominal_delay_does_not_overflow_on_a_huge_retry_number() {
        assert_eq!(policy().nominal_delay(u32::MAX), Duration::from_secs(60));
        assert_eq!(policy().nominal_delay(0), Duration::from_secs(1));
    }

    #[test]
    fn jitter_stays_within_25_percent_of_the_nominal_delay() {
        let mut rng = StdRng::seed_from_u64(7);
        let nominal = Duration::from_secs(8);
        for _ in 0..1_000 {
            let wait = jitter(nominal, &mut rng);
            assert!(wait >= nominal.mul_f64(0.75), "{wait:?} is below -25%");
            assert!(wait <= nominal.mul_f64(1.25), "{wait:?} is above +25%");
        }
    }

    #[test]
    fn jitter_actually_spreads_the_delays() {
        let mut rng = StdRng::seed_from_u64(7);
        let waits: std::collections::HashSet<Duration> = (0..100)
            .map(|_| jitter(Duration::from_secs(8), &mut rng))
            .collect();
        assert!(waits.len() > 50, "only {} distinct delays in 100 draws", waits.len());
    }

    #[test]
    fn two_deliveries_with_the_same_base_delay_get_different_delays() {
        let p = policy();
        let mut first = StdRng::seed_from_u64(1);
        let mut second = StdRng::seed_from_u64(2);
        for retry in 1..=4 {
            assert_ne!(
                p.jittered_delay(retry, &mut first),
                p.jittered_delay(retry, &mut second),
                "retry {retry} waited the same time for both deliveries"
            );
        }
    }

    #[test]
    fn a_jittered_wait_never_exceeds_the_cap_plus_jitter() {
        let p = RetryPolicy {
            max_delay: Duration::from_secs(30),
            ..policy()
        };
        let mut rng = StdRng::seed_from_u64(3);
        let ceiling = Duration::from_secs(30).mul_f64(1.0 + JITTER_FRACTION);
        for retry in 1..=64 {
            assert!(p.jittered_delay(retry, &mut rng) <= ceiling, "retry {retry}");
        }
    }
}

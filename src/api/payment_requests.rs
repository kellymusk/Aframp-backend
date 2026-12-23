use axum::extract::{Path, Query, State};
use axum::http::{header, Extensions, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::auth::extractor::AuthUser;
use crate::client_ip::client_ip;
use crate::error::{
    bad_request, bad_request_field, conflict, forbidden, internal, not_found, ApiError, ApiResult,
    ErrorCode,
};
use crate::etag;
use crate::models::{CreatePaymentRequestRequest, PaymentRequest};
use crate::pagination::{Cursor, Page};
use crate::services::{payment_requests, wallets};
use crate::AppState;

#[derive(Serialize)]
pub struct PaymentRequestView {
    pub id: Uuid,
    pub merchant_id: Uuid,
    pub address: String,
    pub network: String,
    pub amount_stroops: i64,
    pub asset: String,
    pub memo: String,
    pub status: String,
    pub expires_at: DateTime<Utc>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Optional merchant-defined description (e.g. "Table 5 order").
    pub description: Option<String>,
    /// SEP-0007 payment URI a Stellar wallet can open directly to pay this
    /// request. `None` for credit assets we don't have a real issuer address
    /// configured for yet (see PRD §9.4) — we don't guess one.
    pub sep7_uri: Option<String>,
}

/// Lightweight public polling payload for customers waiting on a QR payment.
#[derive(Serialize)]
pub struct PaymentRequestStatusView {
    pub status: String,
    /// Present when `status` is `paid` — the row's `updated_at` at mark-paid time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paid_at: Option<DateTime<Utc>>,
}

pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<PaymentRequestView>> {
    let merchant_id = auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })?;
    let req = CreatePaymentRequestRequest::from_json(&body)
        .map_err(|(field, msg)| bad_request_field(field, msg))?;

    // Refuse if the merchant is suspended.
    let merchant = crate::services::users::merchant_by_id(&state.db, merchant_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| bad_request(ErrorCode::MerchantNotFound, "merchant not found"))?;
    if merchant.is_suspended() {
        return Err(crate::error::forbidden(
            ErrorCode::Forbidden,
            "this merchant account has been suspended",
        ));
    }

    let wallet = wallets::wallet_by_merchant(&state.db, merchant_id, "stellar")
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            bad_request(
                ErrorCode::WalletNotFound,
                "create a wallet before generating payment requests",
            )
        })?;

    // Defaults to XLM, not cNGN like withdrawals: XLM is what's actually
    // scannable/testable today (no cNGN issuer address configured yet).
    let asset = req.asset.unwrap_or_else(|| "XLM".into());

    // Optional `Idempotency-Key` (#1648): a network retry from the merchant's
    // backend must not mint a second request (and a second memo/QR) for the
    // same order. Same contract as POST /withdrawals: keys are per merchant,
    // blank is treated as absent, and the length bound matches withdrawals.
    let idempotency_key = headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned);
    if idempotency_key
        .as_ref()
        .is_some_and(|k| k.len() > crate::validation::MAX_IDEMPOTENCY_KEY_LEN)
    {
        return Err(bad_request_field(
            "Idempotency-Key",
            "must be at most 255 characters",
        ));
    }

    let pr = payment_requests::create_payment_request_idempotent(
        &state.db,
        merchant_id,
        wallet.id,
        req.amount_stroops,
        asset,
        req.expires_in_secs,
        req.description,
        idempotency_key.as_deref(),
    )
    .await?;

    Ok(Json(to_view(
        &pr,
        &wallet.address,
        &wallet.network,
        state.cngn_issuer.as_deref().map(String::as_str),
    )))
}

pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> ApiResult<impl IntoResponse> {
    let pr = payment_requests::payment_request_by_id(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            not_found(
                ErrorCode::PaymentRequestNotFound,
                "payment request not found",
            )
        })?;

    let wallet = wallets::wallet_by_id(&state.db, pr.wallet_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("payment request references a missing wallet"))?;

    // Status is computed at read time, so a cached copy could show "pending"
    // after the request expired: always revalidate.
    Ok((
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"))],
        Json(to_view(
            &pr,
            &wallet.address,
            &wallet.network,
            state.cngn_issuer.as_deref().map(String::as_str),
        )),
    ))
}

/// Renders the payment request's SEP-0007 URI as a PNG QR code so merchants
/// can display it directly at a POS terminal without a client-side QR library.
///
/// The rendered image is cached in-process keyed by `(id, size)`; the SEP-0007
/// URI for a given request is immutable, so the cache never needs invalidation.
pub async fn qr(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(params): Query<QrParams>,
) -> ApiResult<impl IntoResponse> {
    let size = params.size.unwrap_or(256).clamp(64, 1024) as u32;

    let pr = payment_requests::payment_request_by_id(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            not_found(
                ErrorCode::PaymentRequestNotFound,
                "payment request not found",
            )
        })?;

    let wallet = wallets::wallet_by_id(&state.db, pr.wallet_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("payment request references a missing wallet"))?;

    let sep7_uri = build_sep7_uri(
        &wallet.address,
        pr.amount_stroops,
        &pr.asset,
        &pr.memo,
        state.cngn_issuer.as_deref().map(String::as_str),
        pr.description.as_deref(),
    )
    .ok_or_else(|| {
        bad_request(
            ErrorCode::InvalidParameters,
            "this payment request has no SEP-0007 URI to encode",
        )
    })?;

    let png = qr_png_cached(id, size, &sep7_uri)?;

    Ok(([(header::CONTENT_TYPE, "image/png")], png))
}

/// Requests allowed per client IP per [`STATUS_POLL_WINDOW`] on the public
/// status endpoint. Customer screens are told to poll every 5–10 seconds
/// (≤ 12/min), so 60/min leaves room for several open tabs or customers behind
/// one NAT while making it impractical to scrape request ids.
pub const STATUS_POLL_LIMIT: u32 = 60;
/// Length of one counting window for [`STATUS_POLL_LIMIT`].
pub const STATUS_POLL_WINDOW: Duration = Duration::from_secs(60);
/// Once the limiter tracks this many IPs, expired entries are swept on the
/// next insert so memory stays bounded.
const STATUS_POLL_SWEEP_AT: usize = 10_000;

/// In-process fixed-window rate limiter for the public status endpoint.
///
/// Kept in memory rather than in Postgres (unlike `/login`): the endpoint is
/// hit every few seconds by every waiting customer, so a DB write per poll
/// would cost more than the read it protects. Each instance enforces its own
/// limit, which is acceptable for an anti-scraping control.
pub struct StatusPollLimiter {
    limit: u32,
    window: Duration,
    counters: Mutex<HashMap<IpAddr, (Instant, u32)>>,
}

impl StatusPollLimiter {
    pub fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit,
            window,
            counters: Mutex::new(HashMap::new()),
        }
    }

    /// Counts one request from `ip` at `now`. Returns `Err(retry_after_secs)`
    /// once the request pushes `ip` over the limit for its current window.
    pub fn check(&self, ip: IpAddr, now: Instant) -> Result<(), u64> {
        let mut counters = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        if counters.len() >= STATUS_POLL_SWEEP_AT && !counters.contains_key(&ip) {
            let window = self.window;
            counters.retain(|_, (start, _)| now.duration_since(*start) < window);
        }
        let entry = counters.entry(ip).or_insert((now, 0));
        if now.duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }
        entry.1 = entry.1.saturating_add(1);
        if entry.1 > self.limit {
            let remaining = self.window.saturating_sub(now.duration_since(entry.0));
            Err(remaining.as_secs().max(1))
        } else {
            Ok(())
        }
    }
}

fn status_poll_limiter() -> &'static StatusPollLimiter {
    static LIMITER: OnceLock<StatusPollLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| StatusPollLimiter::new(STATUS_POLL_LIMIT, STATUS_POLL_WINDOW))
}

fn status_poll_rate_limited(retry_after_secs: u64) -> Response {
    // `middleware::retry_after_header` copies `retry_after_secs` into the
    // `Retry-After` header; set it here too so the handler is self-contained.
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(ApiError {
            error: "too many status polls; slow down".into(),
            code: ErrorCode::TooManyRequests,
            field: None,
            retry_after_secs: Some(retry_after_secs),
            request_id: None,
        }),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_secs));
    response
}

/// `GET /payment-requests/{id}/status` — public, unauthenticated,
/// cache-friendly status-only poll for customer devices after they scan a QR.
/// Returns `{ status, paid_at }`. Prefer this over `GET /payment-requests/{id}`
/// when only the payment outcome is needed.
///
/// Rate limited per client IP ([`STATUS_POLL_LIMIT`] per
/// [`STATUS_POLL_WINDOW`]) to prevent scraping; over the limit returns `429`
/// with `Retry-After`.
pub async fn status(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    extensions: Extensions,
) -> ApiResult<Response> {
    if let Some(ip) = client_ip(&headers, &extensions, state.trust_proxy_headers) {
        if let Err(retry_after) = status_poll_limiter().check(ip, Instant::now()) {
            tracing::info!(
                event = "status_poll_rate_limited",
                client_ip = %ip,
                "payment request status poll rate limit exceeded"
            );
            return Ok(status_poll_rate_limited(retry_after));
        }
    }

    let pr = payment_requests::payment_request_by_id(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            not_found(
                ErrorCode::PaymentRequestNotFound,
                "payment request not found",
            )
        })?;

    let status = payment_requests::effective_status(pr.status, pr.expires_at, pr.cancelled_at);
    let paid_at = if status == "paid" {
        Some(pr.updated_at)
    } else {
        None
    };

    let mut response = Json(PaymentRequestStatusView { status, paid_at }).into_response();
    // Short TTL so CDN/browser can coalesce rapid polls without serving stale
    // "pending" for long after a payment flips to paid.
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=5"),
    );
    Ok(response)
}

#[derive(serde::Deserialize)]
pub struct QrParams {
    pub size: Option<i64>,
}

/// In-process cache of rendered QR PNGs keyed by `(payment request id, size)`.
/// Rendered PNGs keyed by `(payment request id, size)`.
type QrCache = Mutex<HashMap<(Uuid, u32), Vec<u8>>>;

fn qr_cache() -> &'static QrCache {
    static CACHE: OnceLock<QrCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn qr_png_cached(id: Uuid, size: u32, contents: &str) -> ApiResult<Vec<u8>> {
    let key = (id, size);
    // Deliberate check-then-compute-then-insert: the lock is released before
    // the (slow) PNG render so concurrent requests for other QR codes are not
    // blocked. Two concurrent misses for the same key may both render; that
    // redundant work is acceptable because rendering is deterministic and the
    // last insert simply overwrites an identical PNG.
    if let Some(cached) = qr_cache().lock().unwrap().get(&key) {
        return Ok(cached.clone());
    }

    let png = render_qr_png(contents, size)?;
    qr_cache().lock().unwrap().insert(key, png.clone());
    Ok(png)
}

fn render_qr_png(contents: &str, size: u32) -> ApiResult<Vec<u8>> {
    use qrcode::QrCode;

    let code = QrCode::new(contents.as_bytes())
        .map_err(|_| internal("failed to encode SEP-0007 URI as a QR code"))?;
    let image = code
        .render::<image::Luma<u8>>()
        .min_dimensions(size, size)
        .build();

    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|_| internal("failed to encode QR code as PNG"))?;
    Ok(png)
}

pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<ListParams>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let merchant_id = auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })?;
    let limit = params.limit.unwrap_or(50).clamp(1, 200);
    let status = match params.status.as_deref().map(str::trim) {
        Some(s) if !LIST_STATUSES.contains(&s) => {
            return Err(bad_request_field(
                "status",
                "must be one of pending, paid, partial, expired, cancelled",
            ))
        }
        other => other,
    };
    let description = match params.description.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(d) if d.chars().count() > MAX_DESCRIPTION_FILTER_LEN => {
            return Err(bad_request_field(
                "description",
                "must be at most 255 characters",
            ))
        }
        Some(d) => Some(d),
    };
    // Asking for cancelled requests implies including them.
    let include_cancelled =
        params.include_cancelled.unwrap_or(false) || status == Some("cancelled");
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };

    // Cheap ETag (#1446/#1605): fingerprint the merchant's requests with one
    // aggregate and answer 304 before running the page query when the client
    // already holds this exact view.
    let fingerprint = payment_requests::list_fingerprint(&state.db, merchant_id)
        .await
        .map_err(internal)?;
    let list_etag = list_etag(
        merchant_id,
        &fingerprint,
        &[
            limit.to_string().as_str(),
            params.cursor.as_deref().unwrap_or(""),
            if include_cancelled { "1" } else { "0" },
            status.unwrap_or(""),
            state.cngn_issuer.as_deref().map(String::as_str).unwrap_or(""),
        ],
    );
    if let Some(not_modified) = etag::not_modified(&headers, &list_etag) {
        return Ok(not_modified);
    }

    let rows = payment_requests::payment_requests_by_merchant_cursor(
        &state.db,
        merchant_id,
        limit,
        cursor,
        include_cancelled,
        status,
        description,
    )
    .await
    .map_err(internal)?;

    let page = Page::new(
        rows.iter()
            .map(|row| row_to_view(row, state.cngn_issuer.as_deref().map(String::as_str)))
            .collect(),
        limit,
        |v: &PaymentRequestView| Cursor {
            created_at: v.created_at,
            id: v.id,
        },
    );
    Ok(etag::json_with_etag(&list_etag, &page))
}

/// Weak ETag for `GET /payment-requests`:
/// `W/"<merchant_id>-<max_updated_at_ms>-<max_cancelled_at_ms>-<total>-<lapsed>-<params hash>"`.
/// Weak because it is derived from row metadata rather than the body bytes.
/// The query-parameter hash keeps different pages/filters from sharing a tag.
fn list_etag(
    merchant_id: Uuid,
    fp: &payment_requests::ListFingerprint,
    params: &[&str],
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for p in params {
        hasher.update(p.as_bytes());
        hasher.update([0u8]);
    }
    let params_hash = hasher.finalize();
    let ms = |t: Option<DateTime<Utc>>| t.map_or(0, |t| t.timestamp_millis());
    format!(
        "W/\"{merchant_id}-{}-{}-{}-{}-{:x}\"",
        ms(fp.max_updated_at),
        ms(fp.max_cancelled_at),
        fp.total,
        fp.lapsed,
        params_hash[..8].iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b)),
    )
}

/// `POST /payment-requests/{id}/expire` — end a pending request immediately.
pub async fn expire(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<PaymentRequestView>> {
    let merchant_id = auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })?;
    let pr = payment_requests::expire(&state.db, id, merchant_id)
        .await
        .map_err(|err| match err {
            // Missing and "belongs to another merchant" look the same.
            payment_requests::ExpireError::NotFound => not_found(
                ErrorCode::PaymentRequestNotFound,
                "payment request not found",
            ),
            payment_requests::ExpireError::NotPending => bad_request(
                ErrorCode::InvalidParameters,
                "only a pending payment request can be expired",
            ),
            payment_requests::ExpireError::Database(e) => internal(e),
        })?;
    let wallet = wallets::wallet_by_id(&state.db, pr.wallet_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("payment request references a missing wallet"))?;
    Ok(Json(to_view(
        &pr,
        &wallet.address,
        &wallet.network,
        state.cngn_issuer.as_deref().map(String::as_str),
    )))
}

/// Soft-delete (archive) a payment request owned by the authenticated merchant.
/// Sets `cancelled_at`; the row remains until the cleanup job hard-deletes
/// expired+cancelled rows older than 30 days.
pub async fn cancel(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<PaymentRequestView>> {
    let merchant_id = auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })?;

    // Distinguish not-found / not-owned / already-cancelled for clearer errors.
    let existing = payment_requests::payment_request_by_id(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            not_found(
                ErrorCode::PaymentRequestNotFound,
                "payment request not found",
            )
        })?;

    if existing.merchant_id != merchant_id {
        return Err(forbidden(
            ErrorCode::Forbidden,
            "cannot cancel another merchant's payment request",
        ));
    }
    if existing.cancelled_at.is_some() {
        return Err(bad_request(
            ErrorCode::InvalidParameters,
            "payment request is already cancelled",
        ));
    }
    // Expired requests can still be archived, but once money has arrived the
    // request is a record of that payment and must stay visible.
    let status = payment_requests::effective_status(existing.status, existing.expires_at, None);
    if status == "paid" || status == "partial" {
        return Err(conflict(
            ErrorCode::PaymentRequestNotCancellable,
            "a paid payment request cannot be cancelled",
        ));
    }

    let pr = payment_requests::cancel_payment_request(&state.db, id, merchant_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            not_found(
                ErrorCode::PaymentRequestNotFound,
                "payment request not found",
            )
        })?;

    let wallet = wallets::wallet_by_id(&state.db, pr.wallet_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal("payment request references a missing wallet"))?;

    Ok(Json(to_view(
        &pr,
        &wallet.address,
        &wallet.network,
        state.cngn_issuer.as_deref().map(String::as_str),
    )))
}

#[derive(serde::Deserialize)]
pub struct ListParams {
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// When true, include soft-deleted (cancelled) requests in the list.
    /// Default: false.
    pub include_cancelled: Option<bool>,
    /// Only requests whose reported status is this one.
    pub status: Option<String>,
    /// Only requests whose description starts with this text
    /// (case-insensitive), e.g. an order number.
    pub description: Option<String>,
}

/// Longest accepted `GET /payment-requests?description=` search term.
const MAX_DESCRIPTION_FILTER_LEN: usize = 255;

/// Values accepted by `GET /payment-requests?status=`.
const LIST_STATUSES: [&str; 5] = ["pending", "paid", "partial", "expired", "cancelled"];

fn to_view(
    pr: &PaymentRequest,
    address: &str,
    network: &str,
    cngn_issuer: Option<&str>,
) -> PaymentRequestView {
    PaymentRequestView {
        id: pr.id,
        merchant_id: pr.merchant_id,
        address: address.to_string(),
        network: network.to_string(),
        amount_stroops: pr.amount_stroops,
        asset: pr.asset.clone(),
        memo: pr.memo.clone(),
        status: payment_requests::effective_status(pr.status, pr.expires_at, pr.cancelled_at),
        expires_at: pr.expires_at,
        cancelled_at: pr.cancelled_at,
        created_at: pr.created_at,
        description: pr.description.clone(),
        sep7_uri: build_sep7_uri(
            address,
            pr.amount_stroops,
            &pr.asset,
            &pr.memo,
            cngn_issuer,
            pr.description.as_deref(),
        ),
    }
}

fn row_to_view(
    row: &payment_requests::PaymentRequestWithWallet,
    cngn_issuer: Option<&str>,
) -> PaymentRequestView {
    PaymentRequestView {
        id: row.id,
        merchant_id: row.merchant_id,
        address: row.address.clone(),
        network: row.network.clone(),
        amount_stroops: row.amount_stroops,
        asset: row.asset.clone(),
        memo: row.memo.clone(),
        status: payment_requests::effective_status(row.status, row.expires_at, row.cancelled_at),
        expires_at: row.expires_at,
        cancelled_at: row.cancelled_at,
        created_at: row.created_at,
        description: row.description.clone(),
        sep7_uri: build_sep7_uri(
            &row.address,
            row.amount_stroops,
            &row.asset,
            &row.memo,
            cngn_issuer,
            row.description.as_deref(),
        ),
    }
}

/// SEP-0007 `pay` URI. Native XLM needs no asset parameters; cNGN is a credit
/// asset, so the URI must name its issuer, and without a configured issuer
/// there is no URI (a guessed issuer would misdirect the payment). Any other
/// asset gets none.
fn build_sep7_uri(
    address: &str,
    amount_stroops: i64,
    asset: &str,
    memo: &str,
    cngn_issuer: Option<&str>,
    description: Option<&str>,
) -> Option<String> {
    let asset_params = match asset {
        "XLM" | "native" => String::new(),
        "cNGN" => format!(
            "&asset_code=cNGN&asset_issuer={}",
            percent_encode(cngn_issuer?)
        ),
        _ => return None,
    };
    let amount = format!(
        "{}.{:07}",
        amount_stroops / 10_000_000,
        amount_stroops % 10_000_000
    );
    // SEP-7 `msg` is shown to the payer by the wallet.
    let msg = description
        .filter(|d| !d.is_empty())
        .map(|d| format!("&msg={}", percent_encode(d)))
        .unwrap_or_default();
    Some(format!(
        "web+stellar:pay?destination={}&amount={}{}&memo={}&memo_type=MEMO_TEXT{}",
        percent_encode(address),
        percent_encode(&amount),
        asset_params,
        percent_encode(memo),
        msg,
    ))
}

/// Percent-encode a SEP-7 query value (RFC 3986): everything except
/// unreserved characters is escaped, so a value can never inject `&`, `=`
/// or `#` into the URI.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_poll_limiter_trips_after_limit_and_resets_next_window() {
        let limiter = StatusPollLimiter::new(3, Duration::from_secs(60));
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let t0 = Instant::now();

        for _ in 0..3 {
            assert!(limiter.check(ip, t0).is_ok());
        }
        let retry_after = limiter.check(ip, t0).expect_err("4th poll must be limited");
        assert!((1..=60).contains(&retry_after));

        // A fresh window starts the count over.
        assert!(limiter.check(ip, t0 + Duration::from_secs(60)).is_ok());
    }

    #[test]
    fn status_poll_limiter_counts_ips_independently() {
        let limiter = StatusPollLimiter::new(1, Duration::from_secs(60));
        let a: IpAddr = "203.0.113.11".parse().unwrap();
        let b: IpAddr = "203.0.113.12".parse().unwrap();
        let t0 = Instant::now();

        assert!(limiter.check(a, t0).is_ok());
        assert!(limiter.check(a, t0).is_err());
        assert!(limiter.check(b, t0).is_ok(), "another IP has its own budget");
    }

    #[test]
    fn status_poll_rate_limited_response_carries_retry_after() {
        let response = status_poll_rate_limited(42);
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response.headers().get(header::RETRY_AFTER).unwrap(),
            &HeaderValue::from(42u64)
        );
    }

    fn query_params(uri: &str) -> Vec<(String, String)> {
        let query = uri.split_once('?').unwrap().1;
        query
            .split('&')
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap();
                (k.to_string(), percent_decode(v))
            })
            .collect()
    }

    fn percent_decode(value: &str) -> String {
        let bytes = value.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                out.push(u8::from_str_radix(&value[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn sep7_uri_encodes_special_characters_in_memo() {
        let uri = build_sep7_uri("GABC", 10_000_000, "XLM", "a&b=c#d e", None, None).unwrap();
        assert_eq!(
            uri,
            "web+stellar:pay?destination=GABC&amount=1.0000000&memo=a%26b%3Dc%23d%20e&memo_type=MEMO_TEXT"
        );
        assert!(!uri.contains('#'));
    }

    #[test]
    fn sep7_uri_cannot_gain_injected_params() {
        let uri = build_sep7_uri("GABC", 1, "native", "x&destination=GEVIL", None, None).unwrap();
        let params = query_params(&uri);
        let keys: Vec<&str> = params.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["destination", "amount", "memo", "memo_type"]);
        assert_eq!(params[0].1, "GABC");
    }

    #[test]
    fn sep7_uri_round_trips_through_a_parser() {
        let memo = "pay #42 & tip = 5%";
        let uri = build_sep7_uri("GDEST", 25_000_000, "XLM", memo, None, None).unwrap();
        let params = query_params(&uri);
        assert_eq!(
            params,
            [
                ("destination".to_string(), "GDEST".to_string()),
                ("amount".to_string(), "2.5000000".to_string()),
                ("memo".to_string(), memo.to_string()),
                ("memo_type".to_string(), "MEMO_TEXT".to_string()),
            ]
        );
    }

    #[test]
    fn sep7_uri_is_none_for_non_native_assets() {
        assert!(build_sep7_uri("GABC", 1, "cNGN", "m", None, None).is_none());
        assert!(build_sep7_uri("GABC", 1, "USDC", "m", Some("GISSUER"), None).is_none());
    }

    #[test]
    fn sep7_uri_for_cngn_names_the_configured_issuer() {
        let uri = build_sep7_uri("GABC", 10_000_000, "cNGN", "m", Some("GISSUER"), None).unwrap();
        let params = query_params(&uri);
        assert!(params.contains(&("asset_code".to_string(), "cNGN".to_string())));
        assert!(params.contains(&("asset_issuer".to_string(), "GISSUER".to_string())));
    }
}

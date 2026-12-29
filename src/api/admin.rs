use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::Html;
use axum::Json;
use futures_util::stream::Stream;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use uuid::Uuid;

use crate::auth::extractor::AdminUser;
use crate::error::{bad_request, internal, not_found, ApiResult, ErrorCode};
use crate::models::{
    AdminAuditLogRow, AdminMerchantRow, AdminOverview, AdminPaymentRequestRow, AdminTransactionRow, AdminUserRow,
    AdminWalletRow, AdminWithdrawalRow, ListParams, Merchant,
};
use crate::pagination::{Cursor, Page};
use crate::services::admin;
use crate::services::merchant_webhooks;
use crate::AppState;

/// Query parameters for `GET /admin/users`. Extends the standard cursor
/// pagination with an optional `q` search term matched against email prefix
/// or exact phone number.
#[derive(Debug, Default, serde::Deserialize)]
pub struct AdminUserListParams {
    #[serde(flatten)]
    pub list: ListParams,
    /// Search term: email prefix or exact phone number.
    pub q: Option<String>,
}

/// Query parameters for `GET /admin/audit-log`: the standard cursor
/// pagination plus an optional exact `action` filter such as `failed_login`.
#[derive(Debug, Default, serde::Deserialize)]
pub struct AuditLogParams {
    #[serde(flatten)]
    pub list: ListParams,
    pub action: Option<String>,
}

/// `GET /admin/audit-log` — admin requests and failed logins (#1267, #1608),
/// newest first. Rows carry client IPs, so it needs the personal-data role.
pub async fn audit_log(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<AuditLogParams>,
) -> ApiResult<Json<Page<AdminAuditLogRow>>> {
    admin.require_pii()?;
    let cursor = match params.list.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let page = admin::audit_log(
        &state.db,
        params.list.admin_limit(),
        cursor,
        params.action.as_deref(),
    )
    .await
    .map_err(internal)?;
    Ok(Json(page))
}

pub async fn overview(
    State(state): State<AppState>,
    admin: AdminUser,
) -> ApiResult<Json<AdminOverview>> {
    admin.require_financials()?;
    let overview = admin::overview(&state.db).await.map_err(internal)?;
    Ok(Json(overview))
}

pub async fn users(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<AdminUserListParams>,
) -> ApiResult<Json<Page<AdminUserRow>>> {
    admin.require_pii()?;
    let cursor = match params.list.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let query = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty());
    let page = admin::users(&state.db, params.list.admin_limit(), cursor, query)
        .await
        .map_err(internal)?;
    Ok(Json(page))
}

/// `GET /admin/users/{id}` — return one user for an admin support lookup.
pub async fn user(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<AdminUserRow>> {
    admin.require_pii()?;
    let row = admin::user(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(ErrorCode::UserNotFound, "user not found"))?;
    Ok(Json(row))
}

pub async fn merchants(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Page<AdminMerchantRow>>> {
    admin.require_pii()?;
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let page = admin::merchants(&state.db, params.admin_limit(), cursor)
        .await
        .map_err(internal)?;
    Ok(Json(page))
}

pub async fn wallets(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Page<AdminWalletRow>>> {
    admin.require_pii()?;
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let page = admin::wallets(&state.db, params.admin_limit(), cursor)
        .await
        .map_err(internal)?;
    Ok(Json(page))
}

/// `GET /admin/merchants/{id}/wallets` — wallets belonging to one merchant.
pub async fn merchant_wallets(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(merchant_id): Path<Uuid>,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Page<AdminWalletRow>>> {
    admin.require_pii()?;
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let page = admin::merchant_wallets(&state.db, merchant_id, params.admin_limit(), cursor)
        .await
        .map_err(internal)?;
    Ok(Json(page))
}

pub async fn transactions(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Page<AdminTransactionRow>>> {
    admin.require_financials()?;
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let page = admin::transactions(&state.db, params.admin_limit(), cursor)
        .await
        .map_err(internal)?;
    Ok(Json(page))
}

pub async fn transaction_by_id(
/// `GET /admin/payments/{id}` — one payment, in the same shape as a
/// `GET /admin/transactions` row.
pub async fn payment(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<AdminTransactionRow>> {
    admin.require_financials()?;
    let row = admin::transaction_by_id(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(ErrorCode::TransactionNotFound, "transaction not found"))?;
    Ok(Json(row))
    let payment = admin::payment(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(ErrorCode::PaymentNotFound, "payment not found"))?;
    Ok(Json(payment))
}

pub async fn withdrawals(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Page<AdminWithdrawalRow>>> {
    admin.require_financials()?;
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let mut page = admin::withdrawals(&state.db, params.admin_limit(), cursor)
        .await
        .map_err(internal)?;
    for row in &mut page.items {
        row.account_number = crate::api::withdrawals::mask_account_number(&row.account_number);
    }
    Ok(Json(page))
}

pub async fn payment_requests(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Page<AdminPaymentRequestRow>>> {
    admin.require_financials()?;
    let cursor = match params.cursor.as_deref() {
        Some(raw) => Some(
            Cursor::decode(raw)
                .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, "invalid cursor"))?,
        ),
        None => None,
    };
    let page = admin::payment_requests(&state.db, params.admin_limit(), cursor)
        .await
        .map_err(internal)?;
    Ok(Json(page))
}

/// Query parameters for `GET /admin/webhooks/health`.
#[derive(Debug, Default, serde::Deserialize)]
pub struct WebhookHealthParams {
    /// Consecutive failed deliveries that make a webhook unhealthy. Defaults
    /// to [`merchant_webhooks::UNHEALTHY_FAILURE_THRESHOLD`]; must be >= 1.
    pub threshold: Option<i64>,
}

/// `GET /admin/webhooks/health` — list merchants whose webhook endpoint has
/// failed `threshold` or more consecutive deliveries. Surfaces silent webhook
/// outages so operators can alert the merchant.
pub async fn webhooks_health(
    State(state): State<AppState>,
    admin: AdminUser,
    Query(params): Query<WebhookHealthParams>,
) -> ApiResult<Json<Vec<merchant_webhooks::UnhealthyWebhook>>> {
    admin.require_pii()?;
    if matches!(params.threshold, Some(t) if t < 1) {
        return Err(bad_request(
            ErrorCode::InvalidParameters,
            "threshold must be at least 1",
        ));
    }
    let rows = merchant_webhooks::unhealthy_webhooks(&state.db, params.threshold)
        .await
        .map_err(internal)?;
    Ok(Json(rows))
}

/// Server-Sent Events stream of live admin activity. Protected by `AdminUser`,
/// so only authenticated admins can subscribe. Events are broadcast from
/// `AppState::admin_events` and forwarded to every connected client.
pub async fn events(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let receiver = state.admin_events.subscribe();
    let stream = BroadcastStream::new(receiver).filter_map(|msg| match msg {
        Ok(event) => Some(Ok(Event::default().event(event.name()).data("{}"))),
        // A lagging client missed some events; skip rather than terminate.
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

/// `POST /admin/merchants/{id}/suspend` — suspend a merchant account.
/// The merchant will receive 403 on /login, /payment-requests, and /withdraw
/// until unsuspended. Suspending twice keeps the original `suspended_at`.
/// The `AdminUser` extractor records the audit log entry.
pub async fn suspend_merchant(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Merchant>> {
    let merchant = admin::suspend_merchant(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(ErrorCode::MerchantNotFound, "merchant not found"))?;
    Ok(Json(merchant))
}

/// `POST /admin/merchants/{id}/unsuspend` — reinstate a suspended merchant.
/// A no-op for a merchant that isn't suspended. The `AdminUser` extractor
/// records the audit log entry.
pub async fn unsuspend_merchant(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Merchant>> {
    let merchant = admin::unsuspend_merchant(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found(ErrorCode::MerchantNotFound, "merchant not found"))?;
    Ok(Json(merchant))
}

/// `POST /admin/users/{id}/unlock` — clear an account lockout applied by the
/// failed-login counter. Also resets `failed_login_count` to 0.
pub async fn unlock_user(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> ApiResult<axum::http::StatusCode> {
    let found = admin::unlock_user(&state.db, id).await.map_err(internal)?;
    if found {
        Ok(axum::http::StatusCode::NO_CONTENT)
    } else {
        Err(not_found(ErrorCode::UserNotFound, "user not found"))
    }
}

/// Static dashboard shell. Unauthenticated by design — it's markup and JS with
/// no data baked in. It logs in through the normal `/login` endpoint (setting
/// the same HttpOnly session cookie a browser client would get) and every data
/// fetch after that rides the cookie same-origin; nothing here bypasses the
/// `AdminUser` check on the JSON routes below.
///
/// The response is `Cache-Control: no-store` so no reverse proxy or CDN keeps
/// a copy: the inline script is pinned by hash in the CSP, and a stale cached
/// page served after a security patch would carry the old script. The ETag is
/// a hash of the whole page (inline script included), so a browser
/// revalidating with `If-None-Match` gets `304 Not Modified` until it changes.
pub async fn dashboard(headers: axum::http::HeaderMap) -> axum::response::Response {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;

    let security_headers = [
        (header::CONTENT_SECURITY_POLICY, dashboard_csp()),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "strict-origin-when-cross-origin"),
        (header::CACHE_CONTROL, DASHBOARD_CACHE_CONTROL),
        (header::ETAG, dashboard_etag()),
    ];

    let revalidated = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|inm| crate::etag::matches_etag(inm, dashboard_etag()));
    if revalidated {
        return (StatusCode::NOT_MODIFIED, security_headers).into_response();
    }

    (security_headers, Html(DASHBOARD_HTML)).into_response()
}

/// Never let a shared cache store the dashboard shell; see [`dashboard`].
pub const DASHBOARD_CACHE_CONTROL: &str = "no-store";

/// Strong ETag for the dashboard: the SHA-256 of the whole page, which changes
/// whenever the inline script (and therefore its CSP hash) changes.
fn dashboard_etag() -> &'static str {
    static ETAG: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ETAG.get_or_init(|| {
        let digest = <sha2::Sha256 as sha2::Digest>::digest(DASHBOARD_HTML.as_bytes());
        format!("\"{digest:x}\"")
    })
pub async fn dashboard() -> impl axum::response::IntoResponse {
    use axum::http::header;
    (
        [
            (header::CONTENT_SECURITY_POLICY, DASHBOARD_CSP),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "strict-origin-when-cross-origin"),
        ],
        Html(DASHBOARD_HTML),
    )
}

const DASHBOARD_HTML: &str = include_str!("admin_dashboard.html");

/// The dashboard is a single self-contained page with one inline `<script>`,
/// so the policy allows exactly that script by hash (any injected script is
/// blocked) and inline styles, and nothing from other origins.
fn dashboard_csp() -> &'static str {
    static CSP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CSP.get_or_init(|| {
        let script = inline_script(DASHBOARD_HTML).expect("admin dashboard has an inline script");
        let digest = <sha2::Sha256 as sha2::Digest>::digest(script.as_bytes());
        format!(
            "default-src 'self'; script-src 'sha256-{}'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
            base64_std(&digest)
        )
    })
}

fn inline_script(html: &str) -> Option<&str> {
    let start = html.find("<script>")? + "<script>".len();
    let end = start + html[start..].find("</script>")?;
    Some(&html[start..end])
}

fn base64_std(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
///
/// The hash is computed by `const fn`s below from the `include_str!`-ed page,
/// so the policy is a true compile-time constant: editing
/// `admin_dashboard.html` changes the hash in the same build, and there is no
/// runtime state that could drift from the served markup.
pub const DASHBOARD_CSP: &str = match core::str::from_utf8(&CSP_BYTES) {
    Ok(csp) => csp,
    Err(_) => panic!("admin dashboard CSP is not valid UTF-8"),
};

const CSP_PREFIX: &str = "default-src 'self'; script-src 'sha256-";
const CSP_SUFFIX: &str = "'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
                          frame-ancestors 'none'; base-uri 'none'; form-action 'self'";
/// Length of a base64-encoded SHA-256 digest (32 bytes, one `=` of padding).
const SHA256_B64_LEN: usize = 44;
const CSP_LEN: usize = CSP_PREFIX.len() + SHA256_B64_LEN + CSP_SUFFIX.len();

/// Byte range of the inline script body, between `<script>` and `</script>`.
#[allow(long_running_const_eval)]
const SCRIPT_RANGE: (usize, usize) = inline_script_range(DASHBOARD_HTML.as_bytes());
#[allow(long_running_const_eval)]
const SCRIPT_SHA256: [u8; 32] =
    sha256(DASHBOARD_HTML.as_bytes(), SCRIPT_RANGE.0, SCRIPT_RANGE.1);
const CSP_BYTES: [u8; CSP_LEN] = build_csp(&base64_sha256(&SCRIPT_SHA256));

const fn build_csp(hash_b64: &[u8; SHA256_B64_LEN]) -> [u8; CSP_LEN] {
    let mut out = [0u8; CSP_LEN];
    let mut o = 0;
    let prefix = CSP_PREFIX.as_bytes();
    let mut i = 0;
    while i < prefix.len() {
        out[o] = prefix[i];
        o += 1;
        i += 1;
    }
    i = 0;
    while i < SHA256_B64_LEN {
        out[o] = hash_b64[i];
        o += 1;
        i += 1;
    }
    let suffix = CSP_SUFFIX.as_bytes();
    i = 0;
    while i < suffix.len() {
        out[o] = suffix[i];
        o += 1;
        i += 1;
    }
    out
}

/// First index at or after `from` where `needle` occurs in `hay`. Fails the
/// build if it is absent.
const fn find(hay: &[u8], needle: &[u8], from: usize) -> usize {
    let mut i = from;
    while i + needle.len() <= hay.len() {
        let mut j = 0;
        while j < needle.len() && hay[i + j] == needle[j] {
            j += 1;
        }
        if j == needle.len() {
            return i;
        }
        i += 1;
    }
    panic!("admin dashboard must contain exactly one inline <script>...</script>");
}

const fn inline_script_range(html: &[u8]) -> (usize, usize) {
    let open = b"<script>";
    let close = b"</script>";
    let start = find(html, open, 0) + open.len();
    let end = find(html, close, start);
    (start, end)
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Byte `idx` of the SHA-256-padded message `data[start..start + len]`,
/// whose padded length is `total`.
const fn padded_byte(data: &[u8], start: usize, len: usize, total: usize, idx: usize) -> u8 {
    if idx < len {
        data[start + idx]
    } else if idx == len {
        0x80
    } else if idx >= total - 8 {
        let bit_len = (len as u64).wrapping_mul(8);
        (bit_len >> (8 * (total - 1 - idx))) as u8
    } else {
        0
    }
}

/// SHA-256 (FIPS 180-4) of `data[start..end]`, evaluable at compile time.
const fn sha256(data: &[u8], start: usize, end: usize) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let len = end - start;
    let total = (len + 9).div_ceil(64) * 64;

    let mut block = 0;
    while block < total {
        let mut w = [0u32; 64];
        let mut t = 0;
        while t < 16 {
            let base = block + t * 4;
            w[t] = ((padded_byte(data, start, len, total, base) as u32) << 24)
                | ((padded_byte(data, start, len, total, base + 1) as u32) << 16)
                | ((padded_byte(data, start, len, total, base + 2) as u32) << 8)
                | (padded_byte(data, start, len, total, base + 3) as u32);
            t += 1;
        }
        while t < 64 {
            let s0 = w[t - 15].rotate_right(7) ^ w[t - 15].rotate_right(18) ^ (w[t - 15] >> 3);
            let s1 = w[t - 2].rotate_right(17) ^ w[t - 2].rotate_right(19) ^ (w[t - 2] >> 10);
            w[t] = w[t - 16]
                .wrapping_add(s0)
                .wrapping_add(w[t - 7])
                .wrapping_add(s1);
            t += 1;
        }

        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        let mut i = 0;
        while i < 64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
            i += 1;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
        block += 64;
    }

    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 8 {
        let bytes = h[i].to_be_bytes();
        out[i * 4] = bytes[0];
        out[i * 4 + 1] = bytes[1];
        out[i * 4 + 2] = bytes[2];
        out[i * 4 + 3] = bytes[3];
        i += 1;
    }
    out
}

/// Standard (RFC 4648, padded) base64 of a 32-byte digest.
const fn base64_sha256(digest: &[u8; 32]) -> [u8; SHA256_B64_LEN] {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = [b'='; SHA256_B64_LEN];
    let mut i = 0;
    let mut o = 0;
    while i < 32 {
        let b0 = digest[i] as u32;
        let b1 = if i + 1 < 32 { digest[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < 32 { digest[i + 2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out[o] = ALPHABET[((n >> 18) & 63) as usize];
        out[o + 1] = ALPHABET[((n >> 12) & 63) as usize];
        if i + 1 < 32 {
            out[o + 2] = ALPHABET[((n >> 6) & 63) as usize];
        }
        if i + 2 < 32 {
            out[o + 3] = ALPHABET[(n & 63) as usize];
        }
        i += 3;
        o += 4;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_std_matches_rfc4648_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_std(plain.as_bytes()), encoded);
        }
    }

    #[test]
    fn dashboard_etag_is_a_quoted_sha256() {
        let etag = dashboard_etag();
        assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
        assert_eq!(etag.len(), 64 + 2, "{etag}");
    }

    #[test]
    fn dashboard_csp_pins_the_inline_script_hash() {
        let csp = dashboard_csp();
        assert!(csp.contains("script-src 'sha256-"), "{csp}");
        assert!(
            !csp.contains("'unsafe-inline'; img")
                || csp.contains("style-src 'self' 'unsafe-inline'")
        );
        assert!(
            !csp.contains("script-src 'unsafe-inline'"),
    fn b64(data: &[u8]) -> String {
        let digest = sha256(data, 0, data.len());
        String::from_utf8(base64_sha256(&digest).to_vec()).unwrap()
    }

    #[test]
    fn const_sha256_matches_known_vectors() {
        assert_eq!(b64(b""), "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=");
        assert_eq!(b64(b"abc"), "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=");
    }

    #[test]
    fn const_sha256_matches_sha2_across_block_boundaries() {
        use sha2::Digest;
        let data: Vec<u8> = (0..300u32).map(|i| (i * 31 % 251) as u8).collect();
        for len in [0, 1, 55, 56, 63, 64, 65, 119, 120, 128, 300] {
            let expected = sha2::Sha256::digest(&data[..len]);
            assert_eq!(&sha256(&data, 0, len)[..], expected.as_slice(), "len {len}");
        }
    }

    #[test]
    fn dashboard_csp_pins_the_served_inline_script_hash() {
        use sha2::Digest;
        let start = DASHBOARD_HTML.find("<script>").unwrap() + "<script>".len();
        let end = start + DASHBOARD_HTML[start..].find("</script>").unwrap();
        let expected = sha2::Sha256::digest(&DASHBOARD_HTML.as_bytes()[start..end]);
        assert_eq!(&SCRIPT_SHA256[..], expected.as_slice());

        let hash = String::from_utf8(base64_sha256(&SCRIPT_SHA256).to_vec()).unwrap();
        assert!(
            DASHBOARD_CSP.contains(&format!("script-src 'sha256-{hash}'")),
            "{DASHBOARD_CSP}"
        );
        assert!(DASHBOARD_CSP.starts_with("default-src 'self'"));
        assert!(DASHBOARD_CSP.contains("frame-ancestors 'none'"));
        assert!(
            !DASHBOARD_CSP.contains("script-src 'unsafe-inline'"),
            "inline scripts must not be allowed wholesale"
        );
    }
}

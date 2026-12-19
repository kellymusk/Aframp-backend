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
    AdminMerchantRow, AdminOverview, AdminPaymentRequestRow, AdminTransactionRow, AdminUserRow,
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
    let page = admin::withdrawals(&state.db, params.admin_limit(), cursor)
        .await
        .map_err(internal)?;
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

/// `GET /admin/webhooks/health` — list merchants whose webhook endpoint has
/// failed `threshold` or more consecutive deliveries. Surfaces silent webhook
/// outages so operators can alert the merchant.
pub async fn webhooks_health(
    State(state): State<AppState>,
    admin: AdminUser,
) -> ApiResult<Json<Vec<merchant_webhooks::WebhookHealthRow>>> {
    admin.require_pii()?;
    let rows = merchant_webhooks::unhealthy_merchants(&state.db)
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
/// until unsuspended.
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
            "inline scripts must not be allowed wholesale"
        );
    }
}

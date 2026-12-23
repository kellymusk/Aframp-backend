/// #1043 — Tests for CORS preflight rejection of unlisted origins.
///
/// The README documents: "an unlisted origin fails preflight" and CORS_ALLOWED_ORIGINS
/// is an explicit allowlist, never mirrored back.  These tests verify that the
/// CorsLayer configured in main.rs enforces that contract.
///
/// Because the CorsLayer is applied outside `router()` (in `main.rs`), the
/// tests build their own layered app here using the same tower_http::cors
/// setup — ensuring the middleware logic is exercised, not just the raw router.
mod common;

use axum::body::Body;
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use axum::Router;
use tower::ServiceExt;

use common::{ensure_merchant, state};

// The origin that is in the allowlist for these tests.
const ALLOWED_ORIGIN: &str = "http://localhost:3001";
// An origin that is NOT in the allowlist.
const BLOCKED_ORIGIN: &str = "http://evil.example.com";

/// Builds an app with the production CORS layer (`aframp::cors_layer`, the
/// one main.rs installs) around the standard `aframp::router`.
fn cors_app(state: aframp::AppState, allowed_origins: &[&str]) -> Router {
    let origins: Vec<HeaderValue> = allowed_origins
        .iter()
        .map(|o| o.parse().expect("valid origin"))
        .collect();
    aframp::router(state).layer(aframp::cors_layer(origins))
}

/// Send an OPTIONS preflight request with the given `Origin` and
/// `Access-Control-Request-Method` headers.
async fn preflight(
    app: Router,
    uri: &str,
    origin: &str,
    method: &str,
) -> (StatusCode, axum::http::HeaderMap) {
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri(uri)
        .header(header::ORIGIN, origin)
        .header("access-control-request-method", method)
        .header("access-control-request-headers", "content-type")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    (status, headers)
}

/// Send a GET request with an `Origin` header (simulates a cross-origin fetch).
async fn cross_origin_get(
    app: Router,
    uri: &str,
    origin: &str,
    token: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap) {
    let mut builder = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header(header::ORIGIN, origin)
        .header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = builder.body(Body::empty()).unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    (status, headers)
}

// ─────────────────────────────────────────────────────────────────────────────
// #1043 test 1: OPTIONS preflight from an unlisted origin gets no ACAO header
// ─────────────────────────────────────────────────────────────────────────────

/// An OPTIONS request from an origin not in the allowlist must NOT receive an
/// `Access-Control-Allow-Origin` response header.  The browser will block the
/// actual request when that header is absent, which is the correct behaviour.
#[tokio::test]
async fn preflight_from_unlisted_origin_has_no_acao_header() {
    let state = state().await;
    let app = cors_app(state, &[ALLOWED_ORIGIN]);

    let (_status, headers) = preflight(app, "/wallet/create", BLOCKED_ORIGIN, "POST").await;

    assert!(
        headers.get("access-control-allow-origin").is_none(),
        "unlisted origin must not receive Access-Control-Allow-Origin; got: {:?}",
        headers.get("access-control-allow-origin")
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// #1043 test 2: OPTIONS preflight from a listed origin gets correct CORS headers
// ─────────────────────────────────────────────────────────────────────────────

/// An OPTIONS request from the allowed origin must receive an
/// `Access-Control-Allow-Origin` header that reflects exactly that origin
/// (never a wildcard), plus `Access-Control-Allow-Credentials: true` (required
/// for cookie-carrying requests).
#[tokio::test]
async fn preflight_from_listed_origin_returns_correct_cors_headers() {
    let state = state().await;
    let app = cors_app(state, &[ALLOWED_ORIGIN]);

    let (status, headers) = preflight(app, "/wallet/create", ALLOWED_ORIGIN, "POST").await;

    // tower_http::cors returns 200 for a successful preflight.
    assert!(
        status.is_success(),
        "preflight from listed origin should succeed, got {status}"
    );

    let acao = headers
        .get("access-control-allow-origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(
        acao, ALLOWED_ORIGIN,
        "ACAO header must echo the exact allowed origin, not a wildcard"
    );

    let acac = headers
        .get("access-control-allow-credentials")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(
        acac, "true",
        "ACAC header must be 'true' so browsers send cookies on credentialed requests"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// #1043 test 3: GET /me from listed origin with valid token succeeds
// ─────────────────────────────────────────────────────────────────────────────

/// A credentialed GET from the allowed origin must succeed (200) and receive
/// a permissive `Access-Control-Allow-Origin` header so the browser can read
/// the response body.
#[tokio::test]
async fn get_me_from_listed_origin_with_token_succeeds() {
    let state = state().await;
    // Build a bare (no-CORS) router just for the sign-up flow — the token is
    // all we need; no cross-origin headers are required here.
    let bare_app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&bare_app, "cors_me_ok").await;

    // Now exercise the CORS-layered app.
    let app = cors_app(state, &[ALLOWED_ORIGIN]);
    let (status, headers) = cross_origin_get(app, "/me", ALLOWED_ORIGIN, Some(&token)).await;

    assert_eq!(
        status,
        StatusCode::OK,
        "GET /me from listed origin with valid token must return 200"
    );

    let acao = headers
        .get("access-control-allow-origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(
        acao, ALLOWED_ORIGIN,
        "response must carry ACAO header so the browser can read the body"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// #1043 test 4: GET /me from unlisted origin gets no ACAO header
// ─────────────────────────────────────────────────────────────────────────────

/// A cross-origin GET from a blocked origin must not receive an
/// `Access-Control-Allow-Origin` header — the browser will refuse to expose
/// the response body, which is the correct security posture even if the
/// underlying handler would have returned 200.
#[tokio::test]
async fn get_me_from_unlisted_origin_has_no_acao_header() {
    let state = state().await;
    let bare_app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&bare_app, "cors_me_blocked").await;

    let app = cors_app(state, &[ALLOWED_ORIGIN]);
    let (_status, headers) = cross_origin_get(app, "/me", BLOCKED_ORIGIN, Some(&token)).await;

    assert!(
        headers.get("access-control-allow-origin").is_none(),
        "unlisted origin must not receive Access-Control-Allow-Origin; got: {:?}",
        headers.get("access-control-allow-origin")
    );
}

/// #1249 — PATCH and DELETE must pass preflight from a listed origin.
#[tokio::test]
async fn preflight_allows_patch_and_delete_from_listed_origin() {
    let state = state().await;
    for method in ["PATCH", "DELETE"] {
        let app = cors_app(state.clone(), &[ALLOWED_ORIGIN]);
        let (status, headers) = preflight(app, "/me", ALLOWED_ORIGIN, method).await;
        assert!(status.is_success(), "{method} preflight failed: {status}");
        let allowed = headers
            .get(header::ACCESS_CONTROL_ALLOW_METHODS)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        assert!(
            allowed.contains(method),
            "{method} missing from Access-Control-Allow-Methods: {allowed}"
        );
    }
}

/// Browsers on an allowed origin can send the withdrawal Idempotency-Key and
/// If-None-Match, and read ETag/Retry-After from responses.
#[tokio::test]
async fn preflight_allows_idempotency_key_and_conditional_headers() {
    let app = cors_app(state().await, &[ALLOWED_ORIGIN]);
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/withdraw")
        .header(header::ORIGIN, ALLOWED_ORIGIN)
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "content-type, idempotency-key, if-none-match",
        )
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let allowed = resp.headers()["access-control-allow-headers"]
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(allowed.contains("idempotency-key"), "{allowed}");
    assert!(allowed.contains("if-none-match"), "{allowed}");

    let (_, headers) = cross_origin_get(app, "/health", ALLOWED_ORIGIN, None).await;
    let exposed = headers["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(
        exposed.contains("etag") && exposed.contains("retry-after"),
        "{exposed}"
    );
}

/// #1452 — a simple GET from an unlisted origin must not get ACAC either.
#[tokio::test]
async fn get_from_unlisted_origin_has_no_credentials_header() {
    let app = cors_app(state().await, &[ALLOWED_ORIGIN]);
    let (_, headers) = cross_origin_get(app, "/health", "https://evil.example.com", None).await;
    assert!(headers.get("access-control-allow-origin").is_none());
    assert!(headers.get("access-control-allow-credentials").is_none());
}

/// #1452 — preflight from https://evil.example.com gets no ACAO header.
#[tokio::test]
async fn preflight_from_evil_https_origin_has_no_acao_header() {
    let app = cors_app(state().await, &[ALLOWED_ORIGIN]);
    let (_, headers) = preflight(app, "/me", "https://evil.example.com", "GET").await;
    assert!(headers.get("access-control-allow-origin").is_none());
}

// ─────────────────────────────────────────────────────────────────────────────
// #1597: Access-Control-Allow-Origin is restricted to the configured origins
// ─────────────────────────────────────────────────────────────────────────────

/// Routes that rely on the HttpOnly session cookie (or a bearer token) — the
/// ones where an overly permissive CORS policy would let any site make
/// credentialed requests on a signed-in user's behalf.
const CREDENTIALED_ROUTES: &[(&str, &str)] = &[
    ("/me", "GET"),
    ("/balance", "GET"),
    ("/wallet/create", "POST"),
    ("/withdraw", "POST"),
    ("/webhooks", "GET"),
    ("/auth/refresh", "POST"),
    ("/auth/change-password", "POST"),
];

/// Origins that must never be granted CORS access when only
/// [`ALLOWED_ORIGIN`] is configured: unrelated sites, `null` (sandboxed
/// iframes / `file://`), and look-alikes that differ from the allowed origin
/// only by scheme, port, or a suffix/prefix on the host.
const UNAUTHORIZED_ORIGINS: &[&str] = &[
    BLOCKED_ORIGIN,
    "https://evil.example.com",
    "null",
    "https://localhost:3001",
    "http://localhost:3002",
    "http://localhost:30011",
    "http://localhost:3001.evil.example.com",
    "http://evil-localhost:3001",
];

fn header_str<'a>(headers: &'a axum::http::HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The ACAO header on every credentialed route, for both the preflight and the
/// actual request, is the exact configured origin and never the `*` wildcard
/// (browsers refuse `*` with credentials, and a policy that emitted it would
/// signal the allowlist had been bypassed).
#[tokio::test]
async fn acao_is_never_wildcard_on_credentialed_routes() {
    let state = state().await;
    let bare_app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&bare_app, "cors_no_wildcard").await;
    let app = cors_app(state, &[ALLOWED_ORIGIN]);

    for &(uri, method) in CREDENTIALED_ROUTES {
        let (status, headers) = preflight(app.clone(), uri, ALLOWED_ORIGIN, method).await;
        assert!(status.is_success(), "{method} {uri} preflight failed: {status}");
        let acao = header_str(&headers, "access-control-allow-origin");
        assert_ne!(acao, Some("*"), "{method} {uri} preflight must not answer `*`");
        assert_eq!(
            acao,
            Some(ALLOWED_ORIGIN),
            "{method} {uri} preflight must echo the configured origin"
        );
    }

    for &(uri, method) in CREDENTIALED_ROUTES.iter().filter(|(_, m)| *m == "GET") {
        let (_, headers) = cross_origin_get(app.clone(), uri, ALLOWED_ORIGIN, Some(&token)).await;
        let acao = header_str(&headers, "access-control-allow-origin");
        assert_ne!(acao, Some("*"), "{method} {uri} must not answer `*`");
        assert_eq!(acao, Some(ALLOWED_ORIGIN), "{method} {uri}");
    }
}

/// A request from an origin outside the allowlist must not be granted access:
/// the ACAO header is either absent or names some other origin, never the
/// requesting one and never `*`. Covers look-alike origins that a naive
/// prefix/suffix match would wrongly accept.
#[tokio::test]
async fn unauthorized_origin_gets_no_matching_acao_header() {
    let state = state().await;
    let bare_app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&bare_app, "cors_unauthorized").await;
    let app = cors_app(state, &[ALLOWED_ORIGIN]);

    for &origin in UNAUTHORIZED_ORIGINS {
        for &(uri, method) in CREDENTIALED_ROUTES {
            let (_, headers) = preflight(app.clone(), uri, origin, method).await;
            let acao = header_str(&headers, "access-control-allow-origin");
            assert!(
                acao.is_none() || (acao != Some(origin) && acao != Some("*")),
                "preflight {method} {uri} from {origin} must not be allowed; ACAO = {acao:?}"
            );
        }

        let (_, headers) = cross_origin_get(app.clone(), "/me", origin, Some(&token)).await;
        let acao = header_str(&headers, "access-control-allow-origin");
        assert!(
            acao.is_none() || (acao != Some(origin) && acao != Some("*")),
            "GET /me from {origin} must not be allowed; ACAO = {acao:?}"
        );
    }
}

/// `Access-Control-Allow-Credentials: true` is sent only alongside the allowed
/// origin. An unauthorized origin must never see it, on preflight or on the
/// actual request, so a browser will never attach the session cookie for it.
#[tokio::test]
async fn credentials_header_is_only_sent_to_the_allowed_origin() {
    let state = state().await;
    let bare_app = aframp::router(state.clone());
    let (token, _) = ensure_merchant(&bare_app, "cors_credentials").await;
    let app = cors_app(state, &[ALLOWED_ORIGIN]);

    let (_, headers) = preflight(app.clone(), "/me", ALLOWED_ORIGIN, "GET").await;
    assert_eq!(
        header_str(&headers, "access-control-allow-credentials"),
        Some("true")
    );
    assert_eq!(
        header_str(&headers, "access-control-allow-origin"),
        Some(ALLOWED_ORIGIN),
        "ACAC: true must be paired with the exact allowed origin"
    );

    let (_, headers) = cross_origin_get(app.clone(), "/me", ALLOWED_ORIGIN, Some(&token)).await;
    assert_eq!(
        header_str(&headers, "access-control-allow-credentials"),
        Some("true")
    );

    for &origin in UNAUTHORIZED_ORIGINS {
        for &(uri, method) in CREDENTIALED_ROUTES {
            let (_, headers) = preflight(app.clone(), uri, origin, method).await;
            assert!(
                headers.get("access-control-allow-credentials").is_none(),
                "preflight {method} {uri} from {origin} must not receive \
                 Access-Control-Allow-Credentials"
            );
        }

        let (_, headers) = cross_origin_get(app.clone(), "/me", origin, Some(&token)).await;
        assert!(
            headers.get("access-control-allow-credentials").is_none(),
            "GET /me from {origin} must not receive Access-Control-Allow-Credentials"
        );
    }
}

use axum::body::Body;
use axum::http::{header, HeaderMap, Response as HttpResponse, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// These bodies are per-merchant and carry state computed at read time (a
/// request can expire between two reads), so no shared cache may store them
/// and clients must revalidate with the ETag on every use.
const REVALIDATE: &str = "private, no-cache";

/// Serializes `body` to JSON, tags it with an ETag derived from a hash of the
/// payload, and returns `304 Not Modified` (no body) when the request's
/// `If-None-Match` already matches — sparing polling frontends the bandwidth
/// of a payload they already have.
pub fn conditional_json<T: Serialize>(headers: &HeaderMap, body: &T) -> Response {
    let payload = match serde_json::to_vec(body) {
        Ok(p) => p,
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize response for etag");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let hash = Sha256::digest(&payload);
    let etag = format!("\"{hash:x}\"");

    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|if_none_match| matches_etag(if_none_match, &etag))
    {
        return HttpResponse::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, etag)
            .header(header::CACHE_CONTROL, REVALIDATE)
            .body(Body::empty())
            .expect("valid 304 response")
            .into_response();
    }

    HttpResponse::builder()
        .status(StatusCode::OK)
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, REVALIDATE)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .expect("valid 200 response")
        .into_response()
}

/// Returns `304 Not Modified` when the request's `If-None-Match` already
/// matches `etag`, without the caller having to load or serialize the body.
/// Pair with [`json_with_etag`] for an ETag computed from something cheaper
/// than the payload (see `docs/proposals/1446-cheap-etag-payment-requests.md`).
pub fn not_modified(headers: &HeaderMap, etag: &str) -> Option<Response> {
    let if_none_match = headers.get(header::IF_NONE_MATCH)?.to_str().ok()?;
    if !matches_etag(if_none_match, etag) {
        return None;
    }
    Some(
        HttpResponse::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, etag)
            .header(header::CACHE_CONTROL, REVALIDATE)
            .body(Body::empty())
            .expect("valid 304 response")
            .into_response(),
    )
}

/// Serializes `body` to JSON and tags it with a caller-supplied `etag`.
pub fn json_with_etag<T: Serialize>(etag: &str, body: &T) -> Response {
    let payload = match serde_json::to_vec(body) {
        Ok(p) => p,
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize response for etag");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    HttpResponse::builder()
        .status(StatusCode::OK)
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, REVALIDATE)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .expect("valid 200 response")
        .into_response()
}

/// `If-None-Match` may carry a comma-separated list of ETags, or `*` to match
/// any. RFC 9110 §13.1.2 requires the weak comparison here, so a `W/` prefix
/// on either side is ignored.
pub fn matches_etag(if_none_match: &str, etag: &str) -> bool {
    if if_none_match.trim() == "*" {
        return true;
    }
    let etag = strip_weak(etag);
    if_none_match
        .split(',')
        .any(|candidate| strip_weak(candidate.trim()) == etag)
}

fn strip_weak(tag: &str) -> &str {
    tag.strip_prefix("W/").unwrap_or(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_exact_list_and_wildcard() {
        assert!(matches_etag("\"a\"", "\"a\""));
        assert!(matches_etag("\"x\", \"a\"", "\"a\""));
        assert!(matches_etag("*", "\"a\""));
        assert!(!matches_etag("\"b\"", "\"a\""));
    }

    #[test]
    fn weak_comparison_ignores_w_prefix() {
        assert!(matches_etag("W/\"a\"", "W/\"a\""));
        assert!(matches_etag("\"a\"", "W/\"a\""));
        assert!(matches_etag("W/\"a\"", "\"a\""));
    }

    #[test]
    fn not_modified_only_on_match() {
        let mut headers = HeaderMap::new();
        assert!(not_modified(&headers, "W/\"a\"").is_none());
        headers.insert(header::IF_NONE_MATCH, "W/\"b\"".parse().unwrap());
        assert!(not_modified(&headers, "W/\"a\"").is_none());
        headers.insert(header::IF_NONE_MATCH, "W/\"a\"".parse().unwrap());
        let resp = not_modified(&headers, "W/\"a\"").expect("should be 304");
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
    }
}

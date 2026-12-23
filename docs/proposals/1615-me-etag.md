# Proposal: #1615 — ETag / `304 Not Modified` on `GET /me`

> Status: ready for maintainer apply. `src/` is a protected path on
> `dev-backend` (see CONTRIBUTING.md), so this change ships as a reviewed
> patch rather than a contributor commit under `src/`.
>
> Coverage to enable when applied: `tests/me_etag.rs` (every test there is
> `#[ignore]`d until then; remove the attributes in the same PR).
> Contract: `openapi.yaml` → `/me` → `get` (already documents `If-None-Match`,
> the `ETag` response header and `304`).

## Problem

Every authenticated frontend session calls `GET /me` to verify the profile. It
runs three queries and re-sends the whole payload every time, even when nothing
has changed. `GET /transactions` and `GET /payment-requests` already answer a
matching `If-None-Match` with `304` (`src/etag.rs`); `/me` should too.

## Why the ETag is not just `user.updated_at` + `merchant.updated_at`

The issue suggests deriving the ETag from those two timestamps. That is not
enough: `MeView` also contains the merchant's **wallet address** and **XLM
balance** (`balances.available` / `pending`), which live in `wallets` and
`balances`. A deposit or withdrawal changes the response without touching
either `updated_at`, so a timestamp-only ETag would keep answering `304` for a
stale balance.

The ETag is therefore derived from a version string made of:

- `users.id` and `users.updated_at` (every `UPDATE users` in `src/` bumps it)
- `merchants.updated_at` (maintained by the `merchants_set_updated_at` trigger)
- the wallet address and the `available` / `pending` balance figures

Including the user id keeps ETags distinct between accounts.

Only the version string is hashed, so a matching `If-None-Match` skips
serializing the body. It does not skip the three queries: the version needs
them. Saving those would need a cheaper "has anything changed" probe and is out
of scope here; the win is the avoided payload and serialization.

## 1. `src/etag.rs` — a versioned variant

`conditional_json` hashes the serialized body. Add a sibling that hashes a
caller-supplied version, and share the header plumbing:

```rust
/// Like [`conditional_json`], but the ETag is derived from `version` — a
/// string that changes whenever the response would — instead of from the
/// serialized body. A matching `If-None-Match` returns `304 Not Modified`
/// without serializing the body at all.
///
/// `version` must cover everything the body is built from; anything left out
/// would let a client keep revalidating a stale response.
pub fn conditional_json_versioned<T: Serialize>(
    headers: &HeaderMap,
    version: &str,
    body: &T,
) -> Response {
    let etag = etag_for(version.as_bytes());

    if client_has(headers, &etag) {
        return not_modified(etag);
    }
    match serde_json::to_vec(body) {
        Ok(payload) => json_response(etag, payload),
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize response for etag");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn etag_for(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    format!("\"{hash:x}\"")
}

fn client_has(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|if_none_match| matches_etag(if_none_match, etag))
}

fn not_modified(etag: String) -> Response {
    HttpResponse::builder()
        .status(StatusCode::NOT_MODIFIED)
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, REVALIDATE)
        .body(Body::empty())
        .expect("valid 304 response")
        .into_response()
}

fn json_response(etag: String, payload: Vec<u8>) -> Response {
    HttpResponse::builder()
        .status(StatusCode::OK)
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, REVALIDATE)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .expect("valid 200 response")
        .into_response()
}
```

Then rewrite the body of the existing `conditional_json` to use the same four
helpers (`etag_for(&payload)`, `client_has`, `not_modified`, `json_response`) so
the two entry points cannot drift.

## 2. `src/api/me.rs` — use it in `get`

```rust
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use crate::etag;

pub async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
) -> ApiResult<Response> {
    // ... existing queries, unchanged, up to where `wallet` and `balances`
    // are computed ...

    let version = me_version(
        user.id,
        user.updated_at,
        merchant.as_ref().map(|m| m.updated_at),
        wallet.as_deref(),
        balances.as_ref(),
    );

    let view = MeView { /* ... unchanged fields ... */ };
    Ok(etag::conditional_json_versioned(&headers, &version, &view))
}

/// What the `GET /me` ETag is derived from: `users.updated_at` and
/// `merchants.updated_at` (every profile edit bumps one of them) plus the
/// wallet address and XLM balance figures, which live in other tables and move
/// without touching either timestamp. Leaving the balances out would let a
/// client keep getting `304` for a stale balance.
fn me_version(
    user_id: Uuid,
    user_updated_at: DateTime<Utc>,
    merchant_updated_at: Option<DateTime<Utc>>,
    wallet: Option<&str>,
    balances: Option<&BalanceSummary>,
) -> String {
    format!(
        "me|user:{}@{}|merchant:{}|wallet:{}|available:{}|pending:{}",
        user_id,
        user_updated_at.timestamp_micros(),
        merchant_updated_at.map_or_else(|| "none".to_string(), |t| t.timestamp_micros().to_string()),
        wallet.unwrap_or("none"),
        balances.map_or_else(|| "none".to_string(), |b| b.available.to_string()),
        balances.map_or_else(|| "none".to_string(), |b| b.pending.to_string()),
    )
}
```

`Json<MeView>` is no longer returned, so the handler's response type changes
from `ApiResult<Json<MeView>>` to `ApiResult<Response>`. Nothing else
references `MeView` outside `src/api/me.rs`. The route registration in
`src/lib.rs` (`axum::routing::get(api::me::get)`) needs no change.

CORS needs no change: the global CORS layer in `src/lib.rs` already allows
`If-None-Match` on requests and exposes `ETag` on responses, and
`tests/cors_preflight.rs` pins both.

## What `tests/me_etag.rs` pins

| Test | Behaviour |
|---|---|
| `get_me_sends_an_etag_and_revalidation_headers` | `200` with `ETag` and `Cache-Control: private, no-cache` |
| `get_me_returns_304_for_a_matching_if_none_match` | repeat with the ETag → `304`, empty body, same ETag |
| `get_me_is_stable_across_repeated_reads_of_an_unchanged_profile` | the ETag does not churn |
| `get_me_if_none_match_accepts_lists_and_wildcards` | `"a", "b"` lists and `*` |
| `get_me_returns_200_for_a_non_matching_if_none_match` | stale ETag → full `200` |
| `get_me_etag_changes_when_the_profile_changes` | `PATCH /me` invalidates the ETag |
| `get_me_etag_changes_when_the_balance_changes` | a balance change invalidates it (the case a timestamp-only ETag misses) |
| `get_me_etag_differs_between_accounts` | one account's ETag never validates another's |

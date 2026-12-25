# Proposal: #1621 — `GET /balances/supported-assets`

> Status: ready for maintainer apply. `src/` is a protected path on
> `dev-backend` (see CONTRIBUTING.md), so this change ships as a reviewed
> patch rather than a contributor commit under `src/`.
>
> Contract: `openapi.yaml` (`/balances/supported-assets`, `SupportedAsset`) and
> `API.md`. Coverage: `tests/supported_assets_flow.rs`, all `#[ignore]`d until
> this lands (remove the attributes in the same PR).

## Relation to proposal 1247

[1247](1247-balance-supported-assets.md) puts a `supported_assets` list *inside*
the `GET /balance` envelope and zero-fills the balances. This issue asks for a
separate, small endpoint with richer entries
(`{ asset, network, min_deposit_stroops }`). They are compatible, and they
should read from the **same table** so the two lists cannot drift: define the
static list once and derive `supported_assets: ["XLM", "cNGN"]` from it when
1247 is implemented.

## Change

### `src/api/balances.rs`

```rust
use axum::Json;
use serde::Serialize;

use crate::auth::extractor::AuthUser;

/// An asset merchants can be paid in. This is the single source of truth for
/// "what do we support": `GET /balances/supported-assets` serves it as is, and
/// the `supported_assets` field of `GET /balance` (proposal 1247) should be
/// derived from it.
#[derive(Debug, Serialize)]
pub struct SupportedAsset {
    pub asset: &'static str,
    pub network: &'static str,
    pub min_deposit_stroops: i64,
}

pub const SUPPORTED_ASSETS: &[SupportedAsset] = &[
    SupportedAsset { asset: "XLM", network: "stellar", min_deposit_stroops: 10_000_000 },
    SupportedAsset { asset: "cNGN", network: "stellar", min_deposit_stroops: 10_000_000 },
];

pub async fn supported_assets(_auth: AuthUser) -> Json<&'static [SupportedAsset]> {
    Json(SUPPORTED_ASSETS)
}
```

The response is the bare array the issue specifies. `AuthUser` keeps it behind
the same session / API-key auth as `GET /balance`; the list itself is not
merchant-specific, so no database access is needed.

### `src/lib.rs`

Next to the existing balance route:

```rust
.route("/balance", axum::routing::get(api::balances::get))
.route(
    "/balances/supported-assets",
    axum::routing::get(api::balances::supported_assets),
)
```

## Decisions for the maintainers

- **`min_deposit_stroops` values are placeholders.** Nothing in `src/` defines or
  enforces a minimum deposit today (the deposit worker credits any amount), so
  there is no existing number to expose. I used `10_000_000` (1 unit at the
  7-decimal stroop scale) for both assets; for XLM that happens to equal the
  1 XLM minimum balance a new Stellar account needs. Pick the real values, and
  note that until the worker enforces them the field is advice to the payer, not
  a rule.
- **Config vs. constant.** The issue allows "a config or static list". A static
  list keeps this endpoint free of environment surprises. If cNGN should only
  be advertised when `CNGNX_ISSUER_ADDRESS` is configured (cNGN payment requests
  need it), filter the list on that in the handler.
- **Authenticated.** The list is not sensitive, but the audience is merchants and
  every other `/balance*` route requires auth. Dropping `AuthUser` would make it
  public; the contract in `openapi.yaml` would then need `security: []`.

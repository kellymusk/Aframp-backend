# Deploying Aframp Backend

This is the production deployment guide. For local development, see the
[README](README.md#getting-started); for contributing, see
[CONTRIBUTING.md](CONTRIBUTING.md).

There are two supported shapes:

1. **[Cloudflare Containers](#1-cloudflare-containers)** — the scaffold in this
   repo (`wrangler.jsonc` + `cloudflare/worker.ts`). The Worker is the public
   HTTPS edge and proxies every request to a single container running the Axum
   binary built from the `Dockerfile`.
2. **[A VM behind Caddy](#2-a-vm-behind-caddy)** — the binary (or the Docker
   image) on a host you control, with Caddy terminating TLS.

Whichever you choose, read [the single-instance constraint](#the-single-instance-constraint)
first — it applies to both.

---

## Prerequisites

- **PostgreSQL 14 or newer.** Migrations use `date_trunc` with a timezone
  argument (added in 14). Older versions fail with cryptic migration errors.
- **Extensions:** none required on 14+. `gen_random_uuid()` is built in since
  PostgreSQL 13; on older versions it needs `CREATE EXTENSION pgcrypto;`, but
  those versions are unsupported anyway.

## The single-instance constraint

**Run exactly one instance of the backend.** Each process spawns the Stellar
deposit-detection worker (`src/blockchain/worker.rs`), which polls Horizon every
`STELLAR_POLL_INTERVAL_SECS` for every merchant wallet. Two instances means two
independent polling loops racing over the same wallets: duplicated Horizon
traffic (and rate-limit pressure), and two writers competing to record and
promote the same deposits. Other state is process-local too — the login rate
limiter in `src/api/auth.rs` and the unfunded-wallet backoff map in
`src/blockchain/stellar.rs` live in memory, so they silently stop working as
intended across instances.

That's why `wrangler.jsonc` pins `max_instances: 1` and `cloudflare/worker.ts`
routes every request to one named Durable Object (`getByName("primary")`).
Scaling out requires first moving Stellar polling to a singleton job and the
rate limiter to a shared store (e.g. Redis) — don't raise `max_instances`
before that.

### Wallet polling memory

The deposit worker reads pollable wallet cursors from PostgreSQL in bounded
100-wallet batches. It finishes Horizon requests and cursor updates for one
batch before reading the next, so the worker's address-list memory is O(100)
instead of O(total wallets). Horizon request concurrency remains controlled by
`POLL_CONCURRENCY`; increasing the wallet count therefore increases poll time,
not the worker's peak address-list memory.

---

## 1. Cloudflare Containers

### Prerequisites

- A Cloudflare account with **Containers** enabled (Workers Paid plan).
- Node.js 18+ and the repo's npm dependencies: `npm install` (installs
  `wrangler` and `@cloudflare/containers`).
- Docker running locally — `wrangler deploy` builds the image from `Dockerfile`.
- A production **PostgreSQL** database reachable from Cloudflare (e.g. Neon,
  Supabase, RDS). Size `DATABASE_MAX_CONNECTIONS` to its connection limit.
- `sqlx-cli` to run migrations:
  `cargo install sqlx-cli --no-default-features --features rustls,postgres`
- A Stellar system wallet address (`STELLAR_SYSTEM_WALLET_ADDRESS`), a Paystack
  secret key, and — when `OTP_PROVIDER=termii` — Termii credentials.

Authenticate once with `npx wrangler login`.

### Step 1 — configure plain-text vars

Edit the `vars` block in [`wrangler.jsonc`](wrangler.jsonc) (each entry is
commented there). At minimum, replace `CORS_ALLOWED_ORIGINS` with the exact
HTTPS origin of your frontend. If the frontend is on a different origin from
the API, set `COOKIE_SAME_SITE` to `none` (requires `COOKIE_SECURE=true`, which
is already set). Switch `STELLAR_HORIZON_URL` to `https://horizon.stellar.org`
for mainnet.

### Step 2 — set secrets

Never put secrets in `wrangler.jsonc` or commit a `.env`. Store each one as a
Worker secret:

```bash
npx wrangler secret put DATABASE_URL
npx wrangler secret put JWT_SECRET               # >= 32 bytes: openssl rand -hex 32
npx wrangler secret put WEBHOOK_SECRET           # >= 32 bytes
npx wrangler secret put WALLET_ENCRYPTION_KEY    # >= 32 bytes; losing it loses every wallet seed
npx wrangler secret put OTP_HMAC_SECRET          # >= 32 bytes
npx wrangler secret put STELLAR_SYSTEM_WALLET_ADDRESS
npx wrangler secret put PAYSTACK_SECRET_KEY
# When OTP_PROVIDER=termii (the default):
npx wrangler secret put TERMII_API_KEY
npx wrangler secret put TERMII_SENDER_ID
npx wrangler secret put TERMII_WEBHOOK_SECRET
npx wrangler secret put AFRAMP_EDGE_SECRET       # shared secret for Worker callers
```

The Cloudflare Worker is the only public entry point in a Containers deploy.
Every client request must include `X-Aframp-Edge-Secret`; requests without the
secret are rejected at the edge and never reach the backend container. Keep
this value in a secret manager and rotate it when clients are rotated. The
Worker removes the client-provided header before forwarding and overwrites
`X-Forwarded-For` with Cloudflare's `CF-Connecting-IP`, preventing callers from
spoofing the address used by backend audit and rate-limit logic. The scheduled
health keepalive calls the container directly and is not exposed through this
authenticated public path.

> **Known gap — check before deploying.** A Worker secret only reaches the
> Rust process if `cloudflare/worker.ts` forwards it in `AframpContainer.envVars`.
> Today that list forwards `DATABASE_URL`, `JWT_SECRET`, `WEBHOOK_SECRET`,
> `WALLET_ENCRYPTION_KEY`, `STELLAR_SYSTEM_WALLET_ADDRESS`, `PAYSTACK_SECRET_KEY`
> and the plain-text vars — but **not** `OTP_HMAC_SECRET`, `OTP_PROVIDER`,
> `TERMII_API_KEY`, `TERMII_SENDER_ID` or `TERMII_WEBHOOK_SECRET`. Because
> `OTP_HMAC_SECRET` is required at startup, the container exits with
> `OTP_HMAC_SECRET is required` until those entries (and their `Env` fields)
> are added to `cloudflare/worker.ts`. `cloudflare/` is a maintainer-only path;
> see [CONTRIBUTING.md](CONTRIBUTING.md#protected-paths-do-not-modify).

### Step 3 — migrate, then deploy

The container does **not** run migrations. Apply them first, against the
production database:

```bash
DATABASE_URL='postgres://...production...' sqlx migrate run
npx wrangler deploy
```

`wrangler deploy` builds the image, pushes it, and deploys the Worker. The
first container can take several minutes to provision.

### Health-check keepalive (cron trigger)

The container sleeps after `sleepAfter = "10m"` without traffic, and a sleeping
container doesn't poll Stellar. So `wrangler.jsonc` declares a cron trigger
(`*/5 * * * *`), and the Worker's `scheduled()` handler fetches
`http://container.internal/health` every five minutes, waking the container if
needed. `GET /health` returns `200` with `{"status":"ok","version":"..."}`; the
handler throws on any other status so the cron run is marked failed in the
Cloudflare dashboard rather than silently "succeeding".

If you rename `/health`, update `scripts/health_path.ts`, `cloudflare/worker.ts`
and the Rust route together — `tests/health_keepalive.rs` checks they agree.
Optionally set the GitHub repository variable `HEALTH_CHECK_URL` (Worker
origin, no trailing slash) to enable the 10-minute external monitor in
`.github/workflows/health-monitor.yml`.

---

## 2. A VM behind Caddy

The server speaks plain HTTP by design and must sit behind a TLS-terminating
reverse proxy — without one, passwords cross the network in cleartext and the
`Secure` session cookie is never sent. Bind the app to loopback
(`APP_BIND_ADDR=127.0.0.1:3000`, the default) and let Caddy own ports 80/443.

Serve the frontend and API from **one origin** so requests are same-origin,
CORS doesn't apply, and `SameSite=Lax` cookies work without opting into
cross-site sending:

```caddyfile
pay.example.com {
    encode gzip
    header Strict-Transport-Security "max-age=63072000; includeSubDomains"

    handle /api/* {
        uri strip_prefix /api
        reverse_proxy 127.0.0.1:3000
    }
    handle {
        root * /srv/aframp-frontend
        try_files {path} /index.html
        file_server
    }
}
```

Caddy obtains and renews the certificate itself. Run the backend under a
supervisor (systemd, or `docker run --restart unless-stopped` with the image
from `Dockerfile`) with the environment from the checklist below, and run
`sqlx migrate run` before each release that adds a migration. Keep it to
**one** process — see [the single-instance constraint](#the-single-instance-constraint).

### HSTS

When `APP_ENV=production` the backend emits
`Strict-Transport-Security: max-age=63072000; includeSubDomains` on every
response itself, so HSTS is present even if the proxy forgets it. The
`header Strict-Transport-Security` directive in the Caddyfile above is
therefore a defense-in-depth duplicate: the backend only adds the header when
it is not already set (`if_not_present`), so the proxy's value wins whenever
both are configured. Keep the two in sync, or drop the Caddy directive and let
the backend own it.

HSTS must only ever be served from an HTTPS origin — browsers that receive it
over plain HTTP ignore it, and a misconfigured `max-age` on an HTTP-only host
can lock users out of a working site. `includeSubDomains` additionally
requires **every** subdomain of the domain to be reachable over HTTPS; if any
subdomain is HTTP-only, remove `includeSubDomains` from both the backend and
the proxy. In local development (`APP_ENV` unset or `development`) the header
is suppressed entirely, so plain-HTTP `localhost` is unaffected.

Behind a reverse proxy the backend's socket peer is the proxy, so per-IP
login limits and the IPs in the auth audit logs would all be the proxy's. Set
`TRUST_PROXY_HEADERS=true` to take the client address from `X-Forwarded-For`
instead. Set `TRUSTED_PROXY_COUNT` (default `1`) to the number of proxies you
run in front of the backend. Each one appends the address it received the
request from, so the backend takes the rightmost `TRUSTED_PROXY_COUNT` entries
and uses the leftmost of those; everything further left is whatever the client
sent and is ignored. If the header has fewer entries than that, the socket peer
is used. Enable it only when the backend is reachable solely through those
proxies: otherwise a client can set the header directly and choose its own
address.

On a VM there's no Worker cron; the process stays up on its own, so no
keepalive is needed. Point an uptime monitor at `https://<host>/api/health`.

---

## Production environment checklist

Startup fails fast with a descriptive error if a required var is missing or a
secret is shorter than 32 bytes. See `src/config.rs` and `.env.example`.

All configuration is read once, by `Config::from_env()` in `src/config.rs`.
Every required variable that is unset or blank is reported in one error, so a
fresh deploy shows the full list on its first failed start:

```
missing required environment variables: JWT_SECRET, OTP_HMAC_SECRET (see .env.example and DEPLOY.md)
```

Optional numeric settings (`STELLAR_POLL_INTERVAL_SECS`,
`STELLAR_POLL_CONCURRENCY`, `STELLAR_MIN_CONFIRMATIONS`, the `DATABASE_*` pool
sizes, the deposit thresholds) are also checked. A typo such as `60s`, or a
zero where a positive number is needed, stops startup. These values no longer
fall back to their defaults without a warning.

| Variable | Required | Production value / notes |
|---|---|---|
| `DATABASE_URL` | yes | Production Postgres URL. Secret. |
| `JWT_SECRET` | yes | ≥ 32 bytes, random. Rotating it signs everyone out. Secret. |
| `WEBHOOK_SECRET` | yes | ≥ 32 bytes, random. Secret. |
| `WALLET_ENCRYPTION_KEY` | yes | ≥ 32 bytes. Encrypts wallet seeds at rest — **back it up**; losing it makes every custodial wallet unrecoverable. Secret. |
| `OTP_HMAC_SECRET` | yes | ≥ 32 bytes, random, not reused elsewhere. Secret. |
| `STELLAR_SYSTEM_WALLET_ADDRESS` | yes | The system wallet's public `G...` address. |
| `PAYSTACK_SECRET_KEY` | yes | `sk_live_...` only once the business is activated for Transfers. Secret. |
| `OTP_PROVIDER` | no (`termii`) | Must be `termii` in production; `mock` logs codes instead of sending them. |
| `TERMII_API_KEY` | when `termii` | Secret. |
| `TERMII_SENDER_ID` | when `termii` | A sender ID approved in the Termii dashboard. |
| `TERMII_WEBHOOK_SECRET` | recommended | Signs `/webhooks/termii`; falls back to `TERMII_API_KEY` with a startup warning. Secret. |
| `APP_BIND_ADDR` | no (`127.0.0.1:3000`) | `0.0.0.0:3000` inside a container; loopback behind Caddy. |
| `STELLAR_HORIZON_URL` | no (testnet) | `https://horizon.stellar.org` for mainnet. |
| `STELLAR_POLL_INTERVAL_SECS` | no (`60`) | Deposit polling cadence. Raise it if you exceed [Horizon's hourly quota](#horizon-rate-limits). |
| `STELLAR_POLL_CONCURRENCY` | no (`50`) | Parallel Horizon requests per poll cycle. Use `10` for public Horizon, `25` for testnet. See [Horizon rate limits](#horizon-rate-limits). |
| `STELLAR_MIN_CONFIRMATIONS` | no (`1`) | Ledgers to wait before pending → available. |
| `STELLAR_POLL_INTERVAL_SECS` | no (`60`) | Deposit polling cadence. |
| `STELLAR_POLL_CONCURRENCY` | no (`50`) | Max concurrent Horizon requests per poll cycle; must be > 0. See README tuning notes. |
| `STELLAR_MIN_CONFIRMATIONS` | no (`1`) | Ledgers to wait before pending → available; must be ≥ 1. |
| `CORS_ALLOWED_ORIGINS` | no | Exact HTTPS frontend origin(s), comma-separated. |
| `COOKIE_SECURE` | no (`true`) | Keep `true` in production. |
| `COOKIE_SAME_SITE` | no (`lax`) | `none` only for a cross-origin frontend. |
| `DATABASE_MAX_CONNECTIONS` / `DATABASE_MIN_CONNECTIONS` / `DATABASE_ACQUIRE_TIMEOUT_SECS` | no (`10` / `2` / `30`) | Size to your Postgres tier's connection limit. |
| `LOG_FORMAT` | no (`text`) | `json` for log aggregators. |
| `APP_ENV` | no (`development`) | Set to `production` to enable HSTS (`Strict-Transport-Security: max-age=63072000; includeSubDomains`) on all responses. Suppressed otherwise. |

### Horizon rate limits

Horizon limits requests per client IP: 3,600 per hour by default, though
operators can change it. The deposit worker sends one request per wallet per
poll cycle, so at the default 60-second interval roughly **60 wallets** use up
that quota.

On a `429` the worker pauses all Horizon requests for the `Retry-After` period
and then resumes. Deposits are delayed, not lost. If the logs repeatedly show
`Horizon rate limit hit (429)`:

1. Lower `STELLAR_POLL_CONCURRENCY` (`10` for public Horizon) to smooth bursts.
2. If hourly volume is the problem, raise `STELLAR_POLL_INTERVAL_SECS` or point
   `STELLAR_HORIZON_URL` at a node with a higher limit. Lower concurrency
   doesn't reduce the number of requests per cycle.

> **Cloudflare:** `cloudflare/worker.ts` doesn't currently forward
> `STELLAR_POLL_CONCURRENCY` to the container, so setting it there has no effect
> until it is added to `AframpContainer.envVars`.

Details: [docs/horizon-rate-limits.md](docs/horizon-rate-limits.md).

---

## Post-deploy verification

Replace `$HOST` with the Worker URL (or `https://pay.example.com/api` behind Caddy).

### Wallet encryption-key rotation

Follow [ADR-005](docs/adr/ADR-005-wallet-key-rotation.md) whenever the wallet
encryption key must be rotated. Generate a new 32-byte hex key, keep the
current key in `WALLET_ENCRYPTION_KEY`, set the new value in
`WALLET_ENCRYPTION_KEY_NEW`, and run the one-shot binary against the production
database:

```bash
WALLET_ENCRYPTION_KEY_NEW="$(openssl rand -hex 32)" cargo run --release -- --rotate-key
```

Confirm the wallet-row count and health checks before deploying the new value
as `WALLET_ENCRYPTION_KEY`. Keep the old key available for rollback until the
new deployment has passed verification, then revoke it from the secret store.

1. **Liveness** — `curl -i $HOST/health` → `200` with
   `{"status":"ok","version":"<expected version>"}`.
2. **Startup config** — `npx wrangler tail` (or your process logs) shows no
   `... is required` / `must be at least 32 bytes` errors and no
   `TERMII_WEBHOOK_SECRET` fallback warning.
3. **Database reachable** —
   `curl -i -X POST $HOST/login -H 'content-type: application/json' -d '{"email":"nobody@example.com","password":"wrong-password"}'`
   → `401 INVALID_CREDENTIALS`. A `500` means the app can't reach Postgres.
4. **CORS** — a preflight from your frontend origin succeeds:
   `curl -i -X OPTIONS $HOST/me -H "Origin: https://your-frontend.example" -H 'Access-Control-Request-Method: GET'`
   returns `access-control-allow-origin: https://your-frontend.example`.
5. **Webhook signature check** —
   `curl -i -X POST $HOST/webhooks/termii -H 'content-type: application/json' -d '{}'`
   → `403` (unsigned requests are rejected).
6. **HSTS** — `curl -sI $HOST/health | grep -i strict-transport-security`
   returns `max-age=31536000; includeSubDomains` (requires `APP_ENV=production`).
7. **Cron keepalive** (Cloudflare) — after ~5 minutes, Workers →
   `aframp-backend` → *Cron Events* shows successful runs.
8. **Stellar polling** — logs show the deposit worker polling every
   `STELLAR_POLL_INTERVAL_SECS` with no repeated Horizon errors.
9. **End to end** — sign up a test merchant, create a wallet, send a small
   payment to it, and confirm `GET /balance` reflects it after
   `STELLAR_MIN_CONFIRMATIONS` ledgers.

### Paystack account verification cache

Successful bank-account name lookups are cached in the API process for 10
minutes to avoid repeating Paystack resolution calls during repeated withdrawal
attempts. The cache is intentionally process-local: it is not shared between
workers, containers, or deployments, and it is empty after a restart. Treat it
as a performance optimization only; correctness never depends on a cache hit.
For multi-instance deployments, each instance may therefore perform its own
resolution request. A shared Redis or database-backed cache can be introduced
later if that provider traffic becomes material.

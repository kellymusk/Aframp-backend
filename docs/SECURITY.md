# Security Notes

## JWT revocation on account deletion

When a user account is deleted via `src/services/users.rs` → `anonymize_and_delete()`, the
user row is anonymized and `deleted_at` is set. Setting `deleted_at` causes
`session_is_valid` to return `false` for any subsequent request, which locks the account.

To defend in depth against any path that might short-circuit or cache `session_is_valid`,
`anonymize_and_delete()` also bulk-inserts every unexpired `jti` belonging to the user into
the `revoked_tokens` table (the same table used by `src/auth/jwt.rs` → `revoke()`). Any
in-flight JWT held by the client — or a copy on another device — is therefore rejected with
`401 Unauthorized` once the account is deleted.

### Legacy-token gap

Tokens issued before the `jti` claim was introduced carry `jti = None`. Because they have no
identifier, they can never be inserted into `revoked_tokens` and therefore cannot be revoked
by logout or by account deletion. Such tokens remain valid until they expire naturally.

Mitigations:

- Keep JWT lifetimes short so the exposure window for legacy tokens is bounded.
- Rely on `session_is_valid` (which checks `deleted_at`) as the primary gate for these tokens.
- Rotate the signing key if a legacy token is known to be compromised; this invalidates all
  outstanding tokens at once.

## Login email enumeration protection

`src/api/auth.rs` → `login()` must not leak whether an email address is registered. Two
properties are enforced and covered by tests:

### Uniform rate-limit accounting

`src/services/login_rate_limit.rs` → `hit()` is invoked for **every** `/login` attempt,
before and independently of the user lookup. The counter is keyed by client IP and is
incremented identically whether the submitted email exists or not. As a result, an attacker
cannot distinguish valid from invalid emails by observing how quickly the rate limit trips:
the threshold is the same for both cases. The IP-based limit is checked first (correct for
DoS protection) and the accounting path never branches on email existence.

### Timing-safe credential check

When the email is unknown, `login()` still performs a password hash verification against a
fixed dummy hash before returning the generic `401 Unauthorized` response. This keeps the
response timing for "unknown email" and "wrong password" indistinguishable at the HTTP
level, so timing measurements cannot be used to enumerate accounts. All failure modes return
the same status and body.

## Admin dashboard caching (`GET /admin`)

The dashboard shell is served without authentication on purpose: it is static
markup plus one inline `<script>`, with no data baked in, and every data call it
makes goes through the `AdminUser`-guarded JSON routes.

Its CSP allows that inline script only by its SHA-256 hash. If a reverse proxy
or CDN kept a copy of the page, a security fix to the script could be undone:
the cache would keep serving the old script after the fix ships. To prevent
that, the response is sent with:

- `Cache-Control: no-store`, so no shared or private cache stores the page.
- A strong `ETag` that is the SHA-256 of the page. The ETag changes whenever
  the inline script (and so its CSP hash) changes. A client that revalidates
  with `If-None-Match` gets `304 Not Modified` while the page is unchanged.
  `no-store` still applies, so this matters only to clients that revalidate
  without storing the page.

`tests/admin_guard.rs` checks both headers. Any change to how `/admin` is
served must keep `no-store`.
## CORS policy

Browser sessions travel as an HttpOnly `aframp_session` cookie, so the API
has to send `Access-Control-Allow-Credentials: true` for its own frontend.
That makes the CORS allowlist a security boundary: if any other origin were
allowed, a page on that origin could make credentialed requests (read
`GET /me`, `GET /balance`, start a withdrawal) with the signed-in user's
cookie attached. The policy is built by `aframp::cors_layer` in `src/lib.rs`
and installed in `main.rs`.

### Rules

- **Explicit allowlist only.** Allowed origins come from
  `CORS_ALLOWED_ORIGINS` (comma-separated). Each entry must be a bare origin,
  scheme plus host plus optional port, with no path or query string. Startup
  fails on anything else (`config::parse_cors_origins`).
- **Never `*`.** A wildcard entry is rejected at startup. Browsers refuse
  `Access-Control-Allow-Origin: *` together with credentials anyway, but
  rejecting it means a misconfiguration fails loudly instead of quietly
  breaking the frontend or widening access.
- **Exact match, echoed back.** When the request's `Origin` exactly matches
  an allowlisted origin, `Access-Control-Allow-Origin` echoes that origin.
  Look-alikes don't match: a different scheme (`https://` vs `http://`), a
  different port, or a host with an extra prefix or suffix
  (`app.aframp.com.evil.com`). Neither does `null`. They get no
  `Access-Control-Allow-Origin` header, so the browser blocks the response.
- **Credentials only for allowed origins.**
  `Access-Control-Allow-Credentials: true` is sent only when the request's
  `Origin` is on the allowlist. A plain `allow_credentials(true)` would send
  it on every response, so the layer uses a predicate that checks the
  allowlist.
- **No configured origins means no browser access.** With
  `CORS_ALLOWED_ORIGINS` unset, every cross-origin request fails CORS. API
  clients that send `Authorization: Bearer …` from a server are not
  affected, because CORS is enforced only by browsers.

CORS is not authentication. It stops other sites from *reading* responses
in a victim's browser. Every route still checks the session or bearer token
on its own, and the session cookie's `SameSite` attribute separately limits
cross-site sends.

### Tests

`tests/cors_preflight.rs` pins this policy against the production layer:

- On credentialed routes (`/me`, `/balance`, `/wallet/create`, `/withdraw`,
  `/webhooks`, `/auth/refresh`, `/auth/change-password`), the ACAO header is
  the configured origin and never `*`, for both preflight and actual
  requests.
- Unauthorized and look-alike origins get no ACAO header that matches their
  own origin.
- `Access-Control-Allow-Credentials: true` is sent only to the allowed
  origin.
## Admin dashboard Content-Security-Policy

`GET /admin` (`src/api/admin.rs` → `dashboard()`) serves a static, self-contained page
(`src/api/admin_dashboard.html`, embedded with `include_str!`) with this policy:

```
default-src 'self';
script-src 'sha256-<hash of the inline script>';
style-src 'self' 'unsafe-inline';
img-src 'self' data:;
frame-ancestors 'none';
base-uri 'none';
form-action 'self'
```

| Directive | Why |
|-----------|-----|
| `default-src 'self'` | Nothing loads from another origin; the dashboard only calls this API. |
| `script-src 'sha256-…'` | Only the page's own inline `<script>` may run. Any injected script, inline or remote, is blocked. `'unsafe-inline'` is never allowed for scripts. |
| `style-src 'self' 'unsafe-inline'` | The page uses an inline `<style>` block. Styles can't execute code. |
| `img-src 'self' data:` | Allows inline icons only. |
| `frame-ancestors 'none'` | Clickjacking protection (also sent as `X-Frame-Options: DENY`). |
| `base-uri 'none'` / `form-action 'self'` | Stops an injected `<base>` or `<form>` from redirecting requests or credentials. |

### The script hash is a compile-time constant

`DASHBOARD_CSP` is a `const`. `const fn`s in `src/api/admin.rs` find the `<script>…</script>`
body in the embedded HTML, compute its SHA-256 and base64-encode it at compile time. There is
no lazy initialisation or runtime cache, so:

- the hash always matches the markup compiled into the same binary;
- editing `admin_dashboard.html` changes the policy in the same build, with no further step;
- a page with no inline `<script>` fails the build rather than serving a broken policy.

The page must keep exactly **one** inline `<script>` element written as `<script>` with no
attributes. If a second script is ever needed, extend the constant to hash each one. Do not
fall back to `'unsafe-inline'`.

Coverage: unit tests in `src/api/admin.rs` check the `const` SHA-256 against known vectors and
against the `sha2` crate. `tests/admin_guard.rs` checks that the header on a real `GET /admin`
response pins the hash of the script in that same response body.
## OTP challenge retention

Rows in `otp_challenges` can hold PII: the pending email, name, phone number
and, for signups, the Argon2 hash of the password the user chose before
verifying. They are kept only as long as they are useful:

- A challenge that has been **consumed** or has **expired** becomes eligible
  for deletion once it is **24 hours old** (`created_at`).
- `services::otp::purge_stale_challenges` hard-deletes every eligible row.
- The server runs that purge in a background task at startup and then
  **every hour** (`spawn_otp_challenge_purge` in `src/main.rs`), logging the
  number of rows removed (`purged stale otp_challenges rows`, field `purged`).
  A failed purge is logged at `error` and retried on the next tick.

So no terminal challenge outlives its 24-hour window by more than about an
hour while the service is running. Challenges that are still live (not yet
consumed and not yet expired) are never purged.
## NUBAN / account number data-handling policy

Withdrawal records store the full, raw NUBAN (account number) in the `withdrawals` table.
This is required so that payout submission and reconciliation jobs can reference the exact
destination account. Raw account numbers are therefore treated as sensitive data:

- **Storage:** the raw account number is persisted only in the `withdrawals` table. It must
  never be copied into logs, error messages, analytics events, or any other table.
- **Internal access:** the raw value is exposed only to the payout provider integration and
  the reconciliation paths that must submit or match a payout. Service-layer queries such as
  `withdrawal_by_id_for_merchant` and `withdrawals_by_merchant_cursor` in
  `src/services/withdrawals.rs` return the `Withdrawal` model and are internal-only; callers
  must not serialize the raw field directly.
- **API responses:** every merchant-facing and admin API response must mask the account
  number. Masking is defined as `****` followed by the last four digits (for example
  `****6789`). `src/api/withdrawals.rs` → `to_view()` applies this masking for merchant
  responses, and admin rows (such as `AdminWithdrawalRow` in `src/api/admin.rs`) must apply
  the same masking before the value leaves the process.
- **Tests:** a test asserts that merchant-facing withdrawal endpoints never return a full
  account number, so any regression that surfaces the raw value fails CI.
# HSTS

Production responses include `Strict-Transport-Security: max-age=63072000; includeSubDomains`.
The application emits this header only when `APP_ENV=production`; development and
plain-HTTP environments do not opt browsers into HSTS.


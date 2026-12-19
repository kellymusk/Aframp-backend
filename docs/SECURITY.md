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

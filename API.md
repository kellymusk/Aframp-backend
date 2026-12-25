# Aframp Pay — API reference

Everything documented here is implemented and covered by integration tests against a real Postgres database. Where behaviour is partial or stubbed, it's marked inline rather than omitted.

- **Base URL (dev):** `http://127.0.0.1:3000`
- **Content type:** `application/json` on every request with a body
- **Request body limit:** 64KB (65,536 bytes) by default, configurable server-side via `MAX_REQUEST_BODY_BYTES`. Larger bodies are rejected with `413 Payload Too Large` before reaching any handler. Every current endpoint needs well under 1KB.
- **Machine-readable spec:** [`openapi.yaml`](openapi.yaml) — generate a typed client from it rather than hand-writing calls

---

## Authentication

There are two ways to authenticate. **Browsers should use the cookie.**

### Session cookie (browsers)

`/signup` and `/login` set an `HttpOnly` session cookie:

```
Set-Cookie: aframp_session=<jwt>; HttpOnly; Path=/; SameSite=Lax; Max-Age=86400; Secure
```

Send subsequent requests with `credentials: 'include'` (or nothing at all if the frontend is served same-origin) and the browser attaches it for you. `POST /logout` clears it.

**Do not store the JWT in `localStorage`.** The token is still echoed in the response body for API clients, but a browser that copies it into `localStorage` hands the whole session to any XSS on the page — which is exactly what the `HttpOnly` cookie exists to prevent. Ignore the `token` field; read the login response only for `user_id` and `merchant_id`.

### Bearer token (API clients, scripts, tests)

Non-browser clients send the JWT from the response body as a header:

```
Authorization: Bearer <token>
```

The header takes precedence when both are present.

Tokens are **HS256, valid for 24 hours** either way. Claims are `sub` (user id), `merchant_id`, `iat`, `exp`, and `orig_iat` (when the session was first issued, kept across refreshes).

**CSRF posture:** all mutating routes currently accept JSON only. JSON endpoints are CSRF-safe by construction because a browser cannot trigger a cross-site JSON POST from a form submission without CORS or a script context, and the server is configured with `SameSite=Lax` cookies. If a future form-encoded endpoint is introduced, add an explicit CSRF token, bind it to the session, and reject requests without the matching value. The current posture is intentionally conservative: SameSite=Lax plus JSON-only endpoints.

Two things worth building for up front:

- **`merchant_id` is nullable.** `AuthResponse.merchant_id` and the JWT claim are both optional. Today signup always creates a merchant so it's always present, but the type allows `null` — an account without a merchant gets `400` from every merchant-scoped endpoint, not `401`. Don't assume non-null.
- **Refresh before expiry.** `POST /auth/refresh` swaps a still-valid token for a new 24h one, for up to 7 days from the original login. Once a token has expired (or the 7 days are up), calls return `401` with `{"error":"invalid or expired token","code":"INVALID_CREDENTIALS"}` — treat any `401` on a previously-working call as "send the user back to login."

### CORS

Browser origins must be allowlisted server-side via the `CORS_ALLOWED_ORIGINS` env var (comma-separated, defaults to `http://localhost:3001`). Allowed methods are `GET`, `POST`, `PUT`, `PATCH` and `DELETE` (`PATCH`/`DELETE` are listed proactively so new endpoints don't fail preflight — see #1249); allowed headers are `Authorization` and `Content-Type`. Credentials **are** enabled, so the origin list is never mirrored back — an origin that isn't listed fails preflight.

The supported deployment is **same-origin**: serve the frontend and this API behind one hostname (the reverse proxy routes `/api/*` here) and CORS stops applying at all. Cross-origin cookie auth additionally needs `COOKIE_SAME_SITE=none`, which lets the session ride cross-site requests and reintroduces CSRF as something you have to handle. With the default `SameSite=Lax`, a cross-origin frontend won't get the cookie sent at all and has to fall back to the bearer header.

---

### `AuthUser` vs `AuthMerchant`

- **`AuthUser`** — any authenticated session. Used by account-level routes
  (e.g. `/me`).
- **`AuthMerchant`** — an authenticated session whose user has an associated
  merchant. Merchant-scoped routes (withdrawals, payment requests, wallets,
  transactions) require this; a user with no merchant gets `400
  MERCHANT_NOT_FOUND`.

## Authentication Flow

Sessions are **always two-step** for any account with a verified phone number. Neither `/signup` nor `/login` issues a session — they only fire an OTP. The session is issued exclusively by `POST /verify-otp`.

### Signup flow

```mermaid
sequenceDiagram
    participant C as Client
    participant A as Aframp API
    participant T as Termii (SMS)

    C->>A: POST /signup<br>{ email, password, name, phone_number }
    A->>A: Validate fields (email format, password ≥ 8 chars,<br>phone parses to E.164, not already registered)
    A->>T: Send OTP to phone_number
    A-->>C: 200 { challenge_id, expires_in_secs: 600 }
    Note over C: No session yet.<br>Store challenge_id; show code-entry UI.

    C->>A: POST /verify-otp<br>{ challenge_id, code }
    A->>A: Validate code (10-min window, 5-attempt limit)
    A->>A: INSERT user + merchant (transactional)
    A-->>C: 200 { token, user_id, merchant_id }<br>Set-Cookie: aframp_session=…
    Note over C: Session active. Ignore token<br>in localStorage — use the cookie.
```

**Resend:** re-`POST` to `/signup` with the same email and credentials. There's no separate resend endpoint. Rate limits apply: one send per 60 seconds per phone, and at most 5 sends per hour per phone (`429 TOO_MANY_REQUESTS` if you exceed either).

**Error states during verify-otp:**

| Code | Meaning | What to do |
|---|---|---|
| `OTP_INVALID` | Wrong code (up to 5 attempts before lockout) | Show "wrong code", offer resend |
| `OTP_EXPIRED` | Code older than 10 minutes | Re-POST `/signup` for a new challenge |
| `OTP_LOCKED` | 5 wrong attempts — challenge is dead | Re-POST `/signup` for a new challenge |
| `OTP_CHALLENGE_NOT_FOUND` | Unknown or already-consumed `challenge_id` | Re-POST `/signup` |
| `EMAIL_TAKEN` / `PHONE_TAKEN` | Another account verified between signup and verify | Show conflict message |

---

### Login flow

```mermaid
sequenceDiagram
    participant C as Client
    participant A as Aframp API
    participant T as Termii (SMS)

    C->>A: POST /login<br>{ email, password }
    A->>A: Verify password (constant-time;<br>same 401 for wrong password or unknown email)

    alt Account has a verified phone number (normal case)
        A->>T: Send fresh OTP to phone_number
        A-->>C: 200 { challenge_id, expires_in_secs: 600 }
        Note over C: No session yet.<br>Show code-entry UI.

        C->>A: POST /verify-otp<br>{ challenge_id, code }
        A->>A: Validate code
        A-->>C: 200 { token, user_id, merchant_id }<br>Set-Cookie: aframp_session=…
    else Legacy account — no phone on file (pre-OTP rollout only)
        A-->>C: 200 { token, user_id, merchant_id }<br>Set-Cookie: aframp_session=…
        Note over C: One-step login, no OTP.<br>Only possible for accounts<br>created before OTP existed.
    end
```

**Wrong credentials:** `/login` returns `401 INVALID_CREDENTIALS` for both a wrong password and an unknown email — deliberately identical, so you cannot tell the difference and neither can an attacker.

**Resend during login:** re-`POST` to `/login` with the same credentials. Same rate limits as signup (60 s cooldown, 5 per hour per phone).

---

### Rate limits at a glance

| Action | Limit | Error | Header |
|---|---|---|---|
| OTP send per phone | 1 per 60 seconds | `429 TOO_MANY_REQUESTS` | `Retry-After: <secs>` (how long to wait, ≤ 60) |
| OTP send per phone | 5 per hour | `429 TOO_MANY_REQUESTS` | `Retry-After: <secs>` |
| Wrong OTP guesses | 5 per challenge | `400 OTP_LOCKED` (challenge dead) | — |
| Code validity window | 10 minutes | `400 OTP_EXPIRED` | — |
| `POST /login` per client IP | 20 per 15 minutes | `429 TOO_MANY_REQUESTS` | `Retry-After: <secs>` |
| `GET /payment-requests/{id}/status` per client IP | 60 per minute | `429 TOO_MANY_REQUESTS` | `Retry-After: <secs>` |

When a `429` response is returned, the `Retry-After` header value is the number
of **whole seconds** the client should wait before retrying. Always read this
header; do not hard-code a back-off duration on the client side.

```js
if (res.status === 429) {
    const retryAfter = parseInt(res.headers.get('Retry-After') ?? '60', 10);
    scheduleRetry(retryAfter * 1000); // back off for exactly this long
}
```

---

## Errors

Every error returns the same shape — a human-readable `error` string plus a stable, machine-readable `code` you can branch on:

```json
{ "error": "insufficient available balance", "code": "INSUFFICIENT_BALANCE" }
```

`code` is stable and never changes wording; `error` is written for humans. Match on `code`, never on the `error` string.

| Status | Meaning | Frontend handling |
|---|---|---|
| `400` | Validation failed, or the account has no merchant | Show the `error` string; it's written for humans |
| `415` | `Content-Type` isn't `application/json` on a POST/PUT with a body | Send `Content-Type: application/json` and retry |
| `401` | Missing, malformed, or expired token | Redirect to login |
| `404` | Resource not found | — |
| `409` | Email or phone already registered | Show on the signup form |
| `403` | Authenticated, but not an admin (`/admin/*` only) | Not applicable to merchant-facing routes |
| `429` | OTP resent too soon, or too many times this hour | Read `Retry-After` header (seconds); show the wait; don't auto-retry |
| `502` | Upstream payment provider failed (`PAYOUT_FAILED`) | **Do not retry the same withdrawal.** The withdrawal row is already created (then marked `failed` and the balance refunded). Show the `error` string; let the user start a *new* withdrawal if they want to try again. |
| `500` | Internal error | Generic `INTERNAL_ERROR`; details stay in server logs |

### Error code catalog

Every `ErrorCode` variant defined in `src/error.rs` is listed below, with the HTTP status it travels with and the endpoints that can emit it. Match on `code`; the `error` string is for humans and may change.

| Code | HTTP Status | Description | Endpoints that can return it |
|---|---|---|---|
| `INVALID_PARAMETERS` | `400` | A required field is missing or malformed (short password, empty name/email, unparseable phone, bad `bank_code`/`account_number`, malformed body) | `POST /signup`, `POST /login`, `POST /verify-otp`, `POST /wallet/create`, `POST /payment-requests`, `POST /withdraw` |
| `INVALID_AMOUNT` | `400` | Amount is not positive, or not a whole number of kobo (`amount_stroops` not a multiple of `100000`) | `POST /payment-requests`, `POST /withdraw` |
| `INSUFFICIENT_BALANCE` | `400` | Withdrawal exceeds the merchant's available balance | `POST /withdraw` |
| `UNSUPPORTED_ASSET` | `400` | Withdrawal `asset` isn't `cNGN` | `POST /withdraw` |
| `PAYOUT_FAILED` | `502` | Upstream payment provider (Paystack) rejected the payout; the balance is refunded and the withdrawal is recorded as `failed` | `POST /withdraw` |
| `EMAIL_TAKEN` | `409` | Signup email already registered to a verified account | `POST /signup` |
| `PHONE_TAKEN` | `409` | Signup phone already registered to a verified account | `POST /signup` |
| `INVALID_CREDENTIALS` | `401` | Wrong password or unknown email on login; also any missing, malformed, or expired token on an authenticated route | `POST /login`, every auth-required endpoint |
| `USER_NOT_FOUND` | `404` | Authenticated user no longer exists | Any auth-required endpoint (`GET /me`, `POST /wallet/create`, `GET /wallet`, `POST /payment-requests`, `GET /payment-requests`, `GET /balance`, `GET /transactions`, `POST /withdraw`, `GET /withdrawals`) |
| `MERCHANT_NOT_FOUND` | `400` | Account has no merchant — send the user through onboarding | Any merchant-scoped endpoint (`GET /me`, `POST /wallet/create`, `GET /wallet`, `POST /payment-requests`, `GET /payment-requests`, `GET /balance`, `GET /transactions`, `POST /withdraw`, `GET /withdrawals`) |
| `WALLET_NOT_FOUND` | `400` | No wallet yet, or none created before a payment-request call | `GET /wallet`, `POST /payment-requests` |
| `PAYMENT_REQUEST_NOT_FOUND` | `404` | Payment request id doesn't exist | `GET /payment-requests/{id}` |
| `FORBIDDEN` | `403` | Authenticated but not an admin, on an `/admin/*` route | `/admin/*` routes |
| `OTP_INVALID` | `400` | Wrong code submitted to `/verify-otp` | `POST /verify-otp` |
| `OTP_EXPIRED` | `400` | Code submitted after its 10-minute window | `POST /verify-otp` |
| `OTP_CHALLENGE_NOT_FOUND` | `404` | Unknown or already-consumed `challenge_id` | `POST /verify-otp` |
| `OTP_LOCKED` | `400` | 5 wrong attempts on this challenge — request a new one via `/signup` or `/login` | `POST /verify-otp` |
| `TOO_MANY_REQUESTS` | `429` | OTP resent inside the 60s cooldown, or 5th+ send this hour. The response includes a `Retry-After` header (integer seconds) indicating how long to wait before retrying. | `POST /signup`, `POST /login` |
| `INTERNAL_ERROR` | `500` | Unexpected server error; generic message only | Any endpoint |

> **`INTERNAL_ERROR` is always a `500`.** The response body carries the fixed, safe message `"internal server error"` — never a stack trace, SQL error, or any other internal detail. Those are written to the server logs only. Treat a `500` as "something broke on our side, retry or report it," and never try to parse the `error` string for a cause.
| Code | Status | When it's returned |
|---|---|---|
| `INVALID_PARAMETERS` | `400` | A required field is missing/malformed (e.g. short password, bad account_number/bank_code) |
| `INVALID_AMOUNT` | `400` | Amount is not positive, or not a whole number of kobo |
| `INSUFFICIENT_BALANCE` | `400` | Withdrawal exceeds the available balance |
| `UNSUPPORTED_ASSET` | `400` | Withdrawal asset isn't cNGN |
| `EMAIL_TAKEN` | `409` | Signup email already registered (to a verified account) |
| `PHONE_TAKEN` | `409` | Signup phone already registered (to a verified account) |
| `INVALID_CREDENTIALS` | `401` | Wrong password or unknown email on login |
| `USER_NOT_FOUND` | `404` | Authenticated user no longer exists |
| `MERCHANT_NOT_FOUND` | `400` | Account has no merchant (visit onboarding) |
| `WALLET_NOT_FOUND` | `404` | No wallet yet, or none created before a payment-request call |
| `PAYMENT_REQUEST_NOT_FOUND` | `404` | Payment request id doesn't exist |
| `PAYOUT_FAILED` | `502` | Upstream payment provider rejected the payout. The withdrawal audit row already exists (`status: failed`); balance was refunded. **Do not auto-retry** — retrying creates a duplicate attempt. |
| `FORBIDDEN` | `403` | Authenticated but not an admin, on an `/admin/*` route |
| `OTP_INVALID` | `400` | Wrong code submitted to `/verify-otp` |
| `OTP_EXPIRED` | `400` | Code submitted after its 10-minute window |
| `OTP_LOCKED` | `400` | 5 wrong attempts on this challenge — request a new one |
| `OTP_CHALLENGE_NOT_FOUND` | `404` | Unknown or already-consumed `challenge_id` |
| `TOO_MANY_REQUESTS` | `429` | OTP resent inside the 60s cooldown, or 5th+ send this hour |
| `INTERNAL_ERROR` | `500` | Unexpected server error; generic message only |

---

## Rate Limiting

`429 Too Many Requests` (rate limit / cooldown) and `423 Locked` (temporary
lockout) responses carry a `retry_after_secs` field in the JSON body, and the
server mirrors it as a `Retry-After` header (seconds).

Recommended client behaviour: wait `Retry-After` seconds before retrying; if the
header is missing, fall back to `retry_after_secs`; if both are missing, use
exponential backoff with jitter.

```js
const res = await fetch(url, opts);
if (res.status === 429 || res.status === 423) {
  let wait = Number(res.headers.get("Retry-After"));
  if (!wait) wait = (await res.json()).retry_after_secs ?? 1;
  await new Promise(r => setTimeout(r, wait * 1000));
}
```

## Conventions

**Money is always integer stroops** (`i64`), never a float. 1 unit = `10_000_000` stroops.

```js
const toDisplay = (stroops) => (stroops / 10_000_000).toFixed(7);
const toStroops = (amount) => Math.round(amount * 10_000_000);
```

Conversion reference:

| XLM | Stroops |
|---|---|
| 0.0000001 | 1 (minimum) |
| 1.0000000 | 10,000,000 |
| 2.5000000 | 25,000,000 |
| 50.0000000 | 500,000,000 |
| 100.0000000 | 1,000,000,000 |

Never use floating-point arithmetic to accumulate balances — convert for display only.

**Timestamps** are RFC 3339 / ISO 8601 UTC (`2026-08-13T14:15:34.520195Z`), parseable by `new Date()`.

**Ids** are UUID v4 strings.

---

## Amounts and Denominations

All monetary values in this API are integers denominated in **stroops** — the
smallest unit of Stellar assets. Never send whole units.

- `1 XLM = 10,000,000 stroops`
- `1 cNGN = 10,000,000 stroops`
- `1 cNGN stroop = 100,000 kobo` (i.e. `1 cNGN` = `100 kobo`)

Conversion formula:

```
amount_stroops = whole_units × 10,000,000
```

| Whole units | `amount_stroops` |
|---|---|
| 0.0000001 XLM | 1 (minimum) |
| 1 XLM / 1 cNGN | 10,000,000 |
| 2.5 XLM | 25,000,000 |
| 50 cNGN | 500,000,000 |
| 2,500 cNGN (₦2,500) | 25,000,000,000 |

Example: `₦2,500 = 25,000,000,000 cNGN stroops`.

> **Warning:** the most common integration mistake is sending amounts in whole
> units (e.g. `25`) instead of stroops (`250,000,000`). That creates a payment
> for `0.0000025` units. Always multiply by `10,000,000` before sending, and
> never use floating-point arithmetic to accumulate balances — convert for
> display only.

```js
const toDisplay = (stroops) => (stroops / 10_000_000).toFixed(7);
const toStroops = (amount) => Math.round(amount * 10_000_000);
```

---

## Pagination

`GET /transactions`, `GET /payment-requests` and `GET /withdrawals` return
`{ "data": [...], "next_cursor": "<token>" | null }`, newest first. To get the
next page, repeat the request with `?cursor=<next_cursor>` (same `limit`);
`next_cursor` is `null` on the last page. The cursor is an opaque token — don't
parse or build it. Pages are keyed on `(created_at, id)`, so rows created while
you page never shift or repeat later pages. A malformed cursor returns `400`.

Cursor handling is identical on every list endpoint: omit `cursor` for the
first page; a present but malformed or tampered cursor is always rejected with
the same `400` error body, regardless of endpoint.

### `limit` behaviour

Every list endpoint accepts `?limit=` (default **50**). The value is **clamped**, not rejected:

| You send | You get |
|---|---|
| `limit=10` | 10 rows |
| `limit=0` or a negative value | 1 row (clamped up to the minimum) |
| `limit=200` | 200 rows |
| `limit=99999` | 200 rows (clamped down to the maximum) — **no error, no indication the value was ignored** |

So a client that asks for `limit=99999` receives a normal `200` with at most 200 rows and has no way to tell its value was capped. Treat `next_cursor` as the only signal that more data exists.

> **Planned change (#1126):** out-of-range `limit` values will be rejected with `400 INVALID_PARAMETERS` and a message naming the allowed range, instead of being silently clamped. Until that lands, clamp client-side and don't rely on the server to report the effective limit. See [`docs/proposals/1126-query-limit-error-shape.md`](docs/proposals/1126-query-limit-error-shape.md).

## Endpoints

### `GET /health`
Liveness probe. No auth. Returns `200` with `{"status": "ok", "version": "<crate version>"}`.

### `GET /`
Returns the literal string `aframp` (not JSON). Useful as a smoke test.

---

### `POST /signup`
No auth. **Does not create the account.** Validates the credentials, sends an OTP to `phone_number`, and returns a challenge — the user + merchant only get inserted once `POST /verify-otp` succeeds with the right code. This means the same email can be re-submitted freely (it's the resend path) as long as no prior attempt for it was ever verified.

```json
{ "email": "merchant@example.com", "password": "at-least-8-chars", "name": "Shop Name", "phone_number": "08011122233" }
```

| Field | Limits |
|---|---|
| `email` | Valid address shape; max **254** characters (RFC 5321). Local-part ≤ 64, domain ≤ 255. |
| `password` | Min 8 characters |

**Password character rules:** length is counted in Unicode characters, not bytes. The uppercase and digit checks are ASCII-only (`A–Z`, `0–9`); `Ä` does not count as uppercase. Any non-alphanumeric character counts as "special", but Unicode letters such as `ñ` or `é` are alphanumeric, so they don't satisfy that rule. Non-ASCII characters are otherwise accepted; note they take more bytes (and Argon2 hashing work) per visible character.
| `name` | Non-empty after trim; max **100** characters (validated before the password is hashed) |
| `phone_number` | Nigerian mobile; normalized to E.164 (`+234…`, 13 chars). Oversized / non-NG input is rejected. |

`phone_number` accepts any common Nigerian mobile format (`0801...`, `801...`, `+234801...`, `234801...`) and is normalized to E.164 before storage/sending.

`200` →
```json
{ "challenge_id": "b6b54b1e-...", "expires_in_secs": 600 }
```

Errors: `400` if email is empty/invalid/oversized, password is under 8 characters, name is empty or longer than 100 characters, or the phone doesn't parse. `409` (`EMAIL_TAKEN`/`PHONE_TAKEN`) if either is already registered to a *verified* account. `429` (`TOO_MANY_REQUESTS`) if resent within 60s of the last send, or 5 times inside an hour.

### `POST /login`
No auth. Verifies the password. If the account has a verified phone number, this returns a **fresh OTP challenge** (identical shape to `/signup`'s) instead of a session — full two-factor, every login, no exception for a returning session. Only an account with no phone on file (impossible to create anymore; a relic of accounts made before this existed) logs in synchronously with the old one-step response.

```json
{ "email": "merchant@example.com", "password": "at-least-8-chars" }
```

`200` → either `{ "challenge_id": "...", "expires_in_secs": 600 }` (the normal case) or the full session response described under `/verify-otp` below (legacy accounts only).

Errors: `401` for both a wrong password and an unknown email — deliberately indistinguishable, so don't build a "no such account" message from it. `429` on the same resend rules as signup.

**Rate limit.** Every `/login` attempt counts against two fixed 15-minute windows, stored in Postgres (`login_attempts`) so they hold across restarts and instances:

| Key | Limit per 15 min |
|---|---|
| Email address (case-insensitive) | 5 attempts |
| Client IP (TCP peer address) | 20 attempts |

Going over either returns `429` with `code: "TOO_MANY_REQUESTS"` and a `Retry-After` header giving the seconds until the window resets. A correct password resets that email's counter. Counters expire on their own when their window ends. Behind a reverse proxy the peer address is the proxy's, so the per-IP limit then applies to all traffic through it; the per-email limit still applies.

### `POST /verify-otp`
No auth. The **only** endpoint that ever issues a session, reached from either a signup or a login challenge.

```json
{ "challenge_id": "b6b54b1e-...", "code": "482913" }
```

`200` →
```json
{
  "token": "eyJ0eXAiOiJKV1Qi...",
  "user_id": "2c5e0ee2-7f87-4efb-b1c9-d7e1b3ee0eeb",
  "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a"
}
```
…with the same `Set-Cookie: aframp_session=...` as before. For a signup challenge, the user and merchant are created transactionally at this exact moment, not before.

Errors: `400` `OTP_INVALID` (wrong code — 5 wrong guesses and the challenge is dead, not just that attempt), `OTP_EXPIRED` (codes last 10 minutes), `OTP_LOCKED` (attempts exhausted — restart via `/signup` or `/login` for a new one). `404` `OTP_CHALLENGE_NOT_FOUND` for an unknown or already-consumed `challenge_id`.

### `POST /auth/refresh`
Auth required (bearer or session cookie; the token must not have expired). Returns a new token with the same body shape as `/verify-otp` and resets the session cookie. The new token expires 24h from now, but never more than 7 days after the original login; past that point this returns `401` ("session can no longer be refreshed; log in again"). Refresh doesn't revoke the old token — it stays valid until its own `exp`.

OpenAPI: [`POST /auth/refresh`](openapi.yaml) (`paths./auth/refresh`).

**Request:** no body and no query parameters. Send the current token as `Authorization: Bearer <token>` or let the browser send the `aframp_session` cookie.

```
POST /auth/refresh
Authorization: Bearer eyJhbGciOi...
```

`200` → `AuthResponse`, plus `Set-Cookie: aframp_session=<new token>`:
```json
{
  "token": "eyJhbGciOi...",
  "user_id": "2c5e0ee2-7f87-4efb-b1c9-d7e1b3ee0eeb",
  "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a"
}
```

| Field | Type | Description |
|-------|------|-------------|
| `token` | string | The new JWT. Expires 24h from now, capped at 7 days after the original login. |
| `user_id` | string (UUID) | The signed-in user. |
| `merchant_id` | string (UUID) \| null | The user's merchant; `null` for an account with no merchant. |

| Status | Code | When |
|--------|------|------|
| `401` | `INVALID_CREDENTIALS` | Missing, malformed, expired or revoked token, or the session is more than 7 days past the original login. |

### `POST /auth/change-password`
Auth required (bearer or session cookie).

```json
{ "current_password": "old-password", "new_password": "new-password-123" }
```

Re-proves the current password, then replaces it. `200` → a fresh session with the same body shape as `/verify-otp`, also set as the session cookie, so the device that made the change stays signed in. **Every other session for the account stops working immediately** — including ones that were refreshed via `/auth/refresh`, since refreshes keep the original login time.

Errors: `400` with `field: "new_password"` if it's shorter than 8 characters; `400` with `field: "current_password"` if the current password is wrong (deliberately not `401`, which clients treat as "session expired"); `401` for a missing, expired or already-revoked session.
### `GET /verify-email`
No auth. Consumes the single-use, 24-hour token from the verification email
sent when a signup completes or a resend is requested.

```
GET /verify-email?token=<hex-token>
```

`200` → `{ "email_verified": true }`. Unknown, already-used, or expired tokens
return `400` `INVALID_PARAMETERS` ("invalid or expired email verification
token"), and an empty `token` returns `400` with `field: "token"`.

### `POST /verify-email/resend`
Auth required. Issues a fresh verification link for the signed-in account,
invalidating any previous token. Returns `200` `{ "sent": true }`. Because no
transactional email provider is wired into the backend yet, the link is emitted
through structured logs (`verification_link`).

### `POST /logout`
No auth — a browser holding an expired or malformed session still needs to clear it. Returns `204` and a `Set-Cookie` that expires `aframp_session` immediately.

It also revokes the presented token (the `Authorization: Bearer` header, or the session cookie if no header is sent): the token's `jti` goes on a server-side revocation list until the token would have expired, so a copy of it held elsewhere is rejected with `401` from then on. Other sessions of the same user are unaffected.

**Legacy tokens cannot be revoked.** Tokens issued before the `jti` claim was introduced carry no token id, so there is nothing to put on the revocation list. Logging out with one still returns `204` and clears the cookie, but the token itself keeps working until it expires (at most 24 hours after issue). This is a known limitation, not an error, and it applies only to tokens issued before `jti` existed; every token the server issues today has one. Covered by `logout_with_a_legacy_token_without_jti_succeeds_but_cannot_revoke_it` in `tests/token_revocation.rs`.

### `GET /me`
Auth required. The signed-in user's profile. The JWT carries only ids, so call this after a reload to render anything human-readable without forcing a re-login.

The response also carries the merchant's wallet and balance summary, so a merchant onboarding screen (show the deposit address, show what's been received) needs **one** call instead of `GET /me` + `GET /wallet` + `GET /balance`.

`200` →
```json
{
  "user_id": "2c5e0ee2-7f87-4efb-b1c9-d7e1b3ee0eeb",
  "email": "merchant@example.com",
  "name": "Shop Name",
  "phone_number": "+2348011122233",
  "phone_verified": true,
  "created_at": "2026-08-13T14:15:34.232320Z",
  "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
  "merchant_name": "Shop Name",
  "wallet": {
    "id": "18f4244e-8460-4af9-b268-28bc4b23b9ea",
    "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
    "address": "GDDTPSD7BWERBIKVYXJY4KMBVFCUKNGJB2CS3DWBUUO3IB2CV7BZ5WSR",
    "network": "stellar",
    "created_at": "2026-08-13T14:15:34.518727Z"
  },
  "balances": [
    {
      "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
      "asset": "XLM",
      "available": 100000000000,
      "pending": 0,
      "updated_at": "2026-08-13T14:15:34.520195Z",
      "last_deposit_at": "2026-08-13T14:15:34.520195Z"
    }
  ]
}
```

`merchant_id` and `merchant_name` are `null` for an account with no merchant. The password hash is never serialized.
`phone_number` is `null` for legacy accounts without a number; `phone_verified` is `false` until phone verification succeeds.

**Joined merchant fields:**

| Field | Type | Description |
|---|---|---|
| `wallet` | object \| `null` | The merchant's most recent wallet — the same object `GET /wallet` returns. `null` when no wallet has been created yet (the signal to run `POST /wallet/create`), and also `null` for an account with no merchant. |
| `balances` | array | One entry per asset the merchant has ever held — the same rows `GET /balance` returns. `[]` for a new merchant, or for an account with no merchant. |

`wallet.address` is the deposit address to show the merchant. Because `wallet` is `null` until onboarding creates one, handle that case explicitly rather than assuming an address is present. See [`docs/proposals/1128-me-join.md`](docs/proposals/1128-me-join.md).

---

### `GET /merchants/me`
Auth required. The signed-in user's merchant profile on its own, separate from `GET /me`. Returns the full `Merchant` model so richer business data (address, logo, bank account, verification status) can grow here without bloating the auth-identity endpoint.

`200` →
```json
{
  "id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
  "user_id": "2c5e0ee2-7f87-4efb-b1c9-d7e1b3ee0eeb",
  "name": "Shop Name",
  "email": "merchant@example.com",
  "email_notifications_enabled": true,
  "unsubscribe_token": null,
  "suspended_at": null,
  "created_at": "2026-08-13T14:15:34.232320Z",
  "updated_at": "2026-08-13T14:15:34.232320Z"
}
```
`404` with `MERCHANT_NOT_FOUND` when the account has no merchant profile. `email`, `unsubscribe_token` and `suspended_at` are `null` when unset.

---

### `PATCH /me`
Auth required. Body: `{ "name"?: string, "phone_number"?: string }` (at least one). A new `name` (trimmed, 1–100 characters) applies immediately. A new `phone_number` (any common Nigerian format, normalized to `+234…`) is **not** switched yet: an OTP is sent to it and the response includes `phone_verification: { challenge_id, expires_in_secs }`. Complete it with `POST /verify-otp` (as at signup) to move the account to the new number.

`200` → `{ "name": "...", "phone_number": "<number on file>", "phone_verification": null | {...} }`. `400` with `field` for invalid input, `409` if the number belongs to another account, `429` if OTP sends to that number are rate limited.

### `PATCH /users/me`
Alias of `PATCH /me` for user name (and phone) changes; same body, rules and response.

### `PATCH /merchants/me`
Auth required (merchant account). Body: `{ "name"?: string, "email"?: string }` (at least one). A new `name` (trimmed, 1–100 characters, same rules as `validate_name`) applies immediately. A new `email` is **not** switched yet: it is stored as `pending_email` and a confirmation token is sent to the new address (valid for 30 minutes).

`200` → `{ "merchant_id": "...", "name": "...", "email": "<address on file>" | null, "pending_email": null | "..." }`. `400` with `field` for invalid input.

### `POST /merchants/me/email/confirm`
Auth required. Body: `{ "token": string }`. Moves `pending
Auth required. Body: `{ "token": string }`. Moves `pending_email` into `email`. `200` → same shape as `PATCH /merchants/me`; `400 OTP_INVALID` if the token is wrong or expired, or no change is pending.

### `DELETE /me`
Auth required. Deletes the signed-in account (right to erasure under GDPR / NDPA). Returns `204` and clears the session cookie. Every token issued for the account stops working immediately (including for `/auth/refresh`), and the email can't log in again.

**Data retention:** deletion is a soft delete. Personal data on the account is erased in place — email becomes `deleted-<id>@deleted.invalid`, name becomes "Deleted user", the phone number and password hash are cleared — and pending OTP challenges are removed. Financial records (payments, payment requests, withdrawals, wallets, balances) are kept, still linked to the anonymized account, because they're needed for the audit trail; withdrawal records keep the bank details they were paid out to for the same reason.
### `GET /me/sessions` *(proposed)*
> **Status:** proposed contract, not yet served. See [docs/proposals/1438-me-sessions.md](docs/proposals/1438-me-sessions.md).

Auth required (bearer or session cookie). Lists the caller's active (unexpired, unrevoked) sessions so a user can spot and sign out a device they don't recognise.

OpenAPI: `paths./me/sessions` → `get`.

**Request:** no body and no query parameters.

`200` → a JSON array (not paginated):
```json
[
  {
    "jti": "5b0e6c1e-3f0a-4a77-9d1b-2f6a1c4d8e90",
    "issued_at": "2026-08-13T09:02:11Z",
    "expires_at": "2026-08-14T09:02:11Z",
    "user_agent": "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X)",
    "ip": "203.0.113.7",
    "current": true
  }
]
```

| Field | Type | Description |
|-------|------|-------------|
| `jti` | string | The token id. Pass it to `DELETE /me/sessions/{jti}` to revoke the session. |
| `issued_at` | string (RFC 3339) | When the token was issued. |
| `expires_at` | string (RFC 3339) | When the token stops being accepted. |
| `user_agent` | string \| null | `User-Agent` seen when the session was created, if recorded. |
| `ip` | string \| null | Client IP seen when the session was created, if recorded. |
| `current` | boolean | `true` for the token making this request. |

| Status | Code | When |
|--------|------|------|
| `401` | `INVALID_CREDENTIALS` | Missing, expired or revoked token. |

### `DELETE /me/sessions/{jti}` *(proposed)*
> **Status:** proposed contract, not yet served.

Auth required. Revokes one of the caller's sessions by adding its `jti` to `revoked_tokens`.

OpenAPI: `paths./me/sessions/{jti}` → `delete`.

| Parameter | In | Type | Description |
|-----------|----|------|-------------|
| `jti` | path | string | Token id from `GET /me/sessions`. |

`204` → no body; any later request with that token returns `401`.

| Status | Code | When |
|--------|------|------|
| `401` | `INVALID_CREDENTIALS` | Missing, expired or revoked token. |
| `404` | — | The `jti` isn't an active session of the caller. |

## API keys

A JWT expires in 24 hours and has no refresh endpoint — fine for a browser session, useless for a server that has to keep working overnight. API keys are the credential for that: long-lived, merchant-scoped, and revocable one at a time without disturbing anything else.

A key looks like `sk_test_a1b2c3d4<32 hex chars>`. Send it exactly where a JWT would go:

```
Authorization: Bearer sk_test_a1b2c3d4…
```

Every authenticated endpoint accepts either. The `sk_` prefix is what distinguishes them, so there is no ambiguity and no second header to learn.

### `POST /api-keys`
Auth required (**JWT only** — a key cannot mint another key, so a leaked key cannot be used to establish persistence).

Body: `{ "environment": "test" }` — `test` or `live`, defaulting to `test`.

**Limit:** a merchant can hold at most **10 active (non-revoked) keys**. Creating another returns `409` with code `API_KEY_LIMIT_REACHED` until one is revoked, so rotate by revoking the old key rather than accumulating new ones.

`201` →
```json
{
  "id": "9f0c14a6-0d5f-4b7a-9d7e-27dcbb9e5b41",
  "key_prefix": "sk_test_a1b2c3d4",
  "environment": "test",
  "created_at": "2026-08-31T09:12:44.019Z",
  "created_by_ip": "198.51.100.7",
  "secret": "sk_test_a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4"
}
```

> **`secret` is shown exactly once.** Only its Argon2 hash is stored, so we cannot show it again and neither can a database dump. Store it at the moment of creation; if it is lost, revoke the key and create another.

### `GET /api-keys`
Auth required. Active (non-revoked) keys for the merchant, newest first.
Responses include `created_by_ip` for audit display, and return `key_prefix`,
never the secret — the prefix is what you display in a settings UI to let two
keys apart.
Auth required. Active (non-revoked) keys for the merchant, newest first, paginated like the other list endpoints: `?limit=` (default 50, max 200) and `?cursor=` (the previous page's `next_cursor`). Returns `{ "data": [...], "next_cursor": "..." | null }`; an invalid cursor is `400`. Each key has `key_prefix`, never the secret — the prefix is what you display in a settings UI to let someone tell two keys apart.

### `DELETE /api-keys/{id}`
Auth required. Stamps `revoked_at`; the key stops authenticating immediately. `404` if the id doesn't exist, belongs to another merchant, or was already revoked — the three are deliberately indistinguishable.

### Outbound webhook delivery guarantee

Aframp provides **at-least-once dispatch with database-backed deduplication**.
Each logical event has an `event_id` (for `payment.confirmed`, the payment ID)
and the unique `(webhook_id, event_type, event_id)` constraint means repeated
worker polls create one delivery row and one delivery task. A process crash
after the HTTP request but before the status update can still cause a retry;
receivers must therefore remain idempotent and deduplicate using the event type
and payment ID. Retries of one delivery use the same row and exponential
backoff.

---

### `POST /wallet/create`
Auth required. Generates a **real Stellar ed25519 keypair** for the merchant. The private key is AES-256-GCM encrypted server-side and never leaves it.

```json
{ "network": "stellar" }
```
`network` is optional and defaults to `"stellar"`.

`200` →
```json
{
  "id": "18f4244e-8460-4af9-b268-28bc4b23b9ea",
  "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
  "address": "GDDTPSD7BWERBIKVYXJY4KMBVFCUKNGJB2CS3DWBUUO3IB2CV7BZ5WSR",
  "network": "stellar",
  "created_at": "2026-08-13T14:15:34.518727Z"
}
```

> **Calling this repeatedly creates a new wallet each time.** There's no idempotency guard. `GET /wallet` returns the most recently created one, so a duplicate call silently changes where new payment requests point. Create a wallet once during onboarding and check `GET /wallet` first.

### `GET /wallet`
Auth required. The merchant's most recent wallet. Same shape as above.

Errors: `404 "no wallet created yet"` if none exists — that's the signal to run onboarding, not an error to surface raw.

---

### `POST /payment-requests`
Auth required. **The core POS action.** Creates a request for a specific amount and returns a scannable payload.

```json
{ "amount_stroops": 25000000, "asset": "XLM", "expires_in_secs": 900 }
```

| Field | Required | Default | Notes |
|---|---|---|---|
| `amount_stroops` | yes | — | Must be a positive **integer** (`int64`). Floats (`2.5`) and strings (`"100"`) are rejected with `400` `{ code: "INVALID_PARAMETERS", field: "amount_stroops" }` — not a bare 422. |
| `asset` | no | `"XLM"` | See the cNGN caveat below |
| `expires_in_secs` | no | `900` (15 min) | Integer `int64`, must be between **60 and 86400** (inclusive). Values outside this range are rejected with `400 INVALID_PARAMETERS` — they are **not** silently clamped. A value of `59` or `86401` will fail rather than produce a surprising expiry. |

`200` →
```json
{
  "id": "26b6e670-a8b1-471d-ab0f-773a9a318a6a",
  "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
  "address": "GDDTPSD7BWERBIKVYXJY4KMBVFCUKNGJB2CS3DWBUUO3IB2CV7BZ5WSR",
  "network": "stellar",
  "amount_stroops": 25000000,
  "asset": "XLM",
  "memo": "1f97c93409172a7d",
  "status": "pending",
  "expires_at": "2026-08-13T14:30:34.518727Z",
  "created_at": "2026-08-13T14:15:34.520195Z",
  "sep7_uri": "web+stellar:pay?destination=GDDT...&amount=2.5000000&memo=1f97c93409172a7d&memo_type=MEMO_TEXT"
}
```

**Render `sep7_uri` as the QR code.** It's a [SEP-0007](https://github.com/stellar/stellar-protocol/blob/master/ecosystem/sep-0007.md) payment URI that Stellar wallets open natively. Generate the QR client-side (`qrcode`, `react-qr-code`) — the backend returns the string, not an image.

> **`sep7_uri` is `null` for cNGN.** There's no real cNGN issuer address configured yet, and a guessed issuer would silently misdirect a customer's money. Handle the null case — don't render a broken QR. XLM works today.

**The `memo` is what links a payment to this request.** A customer paying without it still credits the merchant's balance, but the request stays `pending` forever. The SEP-7 URI includes it automatically; if you ever show manual payment instructions, the memo is mandatory.

Errors: `404 "create a wallet before generating payment requests"` if the merchant has no wallet.
Errors: `400 "create a wallet before generating payment requests"` if the merchant has no wallet. Non-integer `amount_stroops` → `400` with `code: "INVALID_PARAMETERS"` and `field: "amount_stroops"`.

**Optional `Idempotency-Key` header.** Send a client-generated key (a UUID is fine) to make a retried create safe: resubmitting the same key returns the **original request unchanged** — same `id`, `memo` and `sep7_uri` — instead of minting a second request (and a second QR code) for the same order. Keys are scoped per merchant, max 255 characters, and a blank header is treated the same as omitting it. Without the header every call still creates a new request.

```
Idempotency-Key: 3f2d9c0a-7b41-4e88-9c2a-6d0f5b7e1a44
```

### `GET /payment-requests`
Auth required. The merchant's own requests, **newest first**. Scoped to the authenticated merchant — you cannot see another merchant's requests.

Query:
- `?limit=` (default 50, clamped 1–200)
- `?cursor=` opaque keyset cursor from a previous page
- `?include_cancelled=true` to include soft-deleted requests (default: excluded)
- `?asset=` only requests for the given asset (e.g. `XLM`, `cNGN`). Case-sensitive, stored verbatim. An unrecognised value returns an empty list rather than a `400` — the asset space is open-ended.

`200` → `{ "data": [ ... ], "next_cursor": "..." | null }`.

Cancelled requests are omitted from the default list so merchants can clean up history without losing the audit trail until the 30-day hard-delete job runs.

### `DELETE /payment-requests/{id}`
Auth required. Soft-deletes (archives) a payment request owned by the authenticated merchant by setting `cancelled_at`. Does **not** permanently remove the row.

`200` → same payment-request object with `status: "cancelled"` and `cancelled_at` set.

Errors:
- `404` if the id does not exist
- `403` if the request belongs to another merchant
- `400` if it was already cancelled

A background job hard-deletes rows that are both expired and cancelled for more than 30 days.
Query: `?limit=` (default 50, clamped 1–200) and `?cursor=` (see [Pagination](#pagination)).

`200` → `{ "data": [ …objects above… ], "next_cursor": "…" | null }`.

**Supports `ETag`/`If-None-Match`.** The response carries a weak `ETag` (`W/"…"`). Send it back as `If-None-Match` on the next poll; an unchanged result comes back as `304 Not Modified` with an empty body instead of the full array. See [Caching](#caching-get-payment-requests) below.

### `GET /payment-requests/{id}`
**No auth** — deliberately public, so a customer's device can read a request before paying.

`200` → same object. `404` if the id doesn't exist.

**Prefer `GET /payment-requests/{id}/status` for customer-side polling** (smaller payload). The full object is still useful when the wallet needs destination/memo/`sep7_uri` before paying.

| `status` | Meaning |
|---|---|
| `pending` | Not yet paid, not yet expired |
| `paid` | A memo-matched payment was detected and confirmed |
| `expired` | `expires_at` passed while still pending |
| `cancelled` | Merchant soft-deleted the request (`cancelled_at` set) |

`expired` is computed at read time, so it's accurate the moment you fetch it. A request that expires and is *then* paid still flips to `paid` — expiry doesn't block correlation. `cancelled` always wins over `expired` at read time.

### `GET /payment-requests/{id}/status`
**No auth** — lightweight public poll for customers after they submit a Stellar payment.

`200` →
```json
{ "status": "pending" }
```
or when paid:
```json
{ "status": "paid", "paid_at": "2026-08-13T14:20:01.000000Z" }
```

Uses the same `effective_status` rules as the full GET (overdue `pending` → `expired`). Response includes `Cache-Control: public, max-age=5` so browsers/CDNs can coalesce rapid polls.

Deposit detection still runs on a timer (`STELLAR_POLL_INTERVAL_SECS`, default 60s), so expect up to ~60s of latency after on-chain confirmation. Poll every 3–5s.

`404` if the id doesn't exist.

**Rate limit:** 60 requests per minute per client IP, to stop request ids being scraped. Over the limit the endpoint returns `429 TOO_MANY_REQUESTS` with `retry_after_secs` in the body and a `Retry-After` header. The recommended 5–10s poll interval stays far below the limit.

#### Payment Request Polling

This is the endpoint to poll from a customer-facing QR payment screen. It's public (no auth), tiny, and cheap to call — but it is not free, so pick a sane interval.

**Recommended interval: 5–10 seconds.** The response carries `Cache-Control: public, max-age=5`, so a poll inside that 5-second window can be served from the browser cache or a CDN without reaching the API at all. Polling faster than 5s buys you nothing — the cached response is identical — and just adds load. Polling much slower than 10s (say every 30s) makes the "Payment received" confirmation feel laggy to the customer.

| Interval | Verdict |
|---|---|
| < 5s (e.g. 100ms) | Wasteful — the `max-age=5` cache means most requests return the same body |
| **5–10s** | **Recommended** — matches the cache window and the ~60s detection latency |
| > 10s | Works, but the customer waits noticeably longer to see "paid" |

Because deposit detection itself runs on a timer (default 60s), the status can't change faster than that regardless of how often you poll. A 5–10s poll interval is already well below that floor.

Stop polling as soon as `status` is anything other than `pending` — `paid`, `expired` or `cancelled` are all terminal.

```js
async function pollPaymentStatus(id, { intervalMs = 5000, signal } = {}) {
  while (!signal?.aborted) {
    const res = await fetch(`${API}/payment-requests/${id}/status`, {
      signal,
      cache: 'default', // honour Cache-Control: public, max-age=5
    });
    if (!res.ok) throw new Error(`status lookup failed: ${res.status}`);

    const { status, paid_at } = await res.json();
    if (status !== 'pending') return { status, paid_at }; // paid | expired | cancelled

    await new Promise((r) => setTimeout(r, intervalMs));
  }
}
```

If you'd rather drive it from a timer, the same rule applies — clear the interval on the first non-`pending` status:

```js
const timer = setInterval(async () => {
  const res = await fetch(`${API}/payment-requests/${id}/status`);
  const { status } = await res.json();
  if (status !== 'pending') {
    clearInterval(timer);
    renderResult(status); // "Payment received" / "QR expired" / "Cancelled"
  }
}, 5000);
```

### `POST /payment-requests/{id}/expire`
Auth required, merchant-scoped. Forces a `pending` request straight to `expired`, without waiting for `expires_at` — e.g. the customer abandoned the session and the merchant wants to regenerate the QR immediately.

Unlike the natural TTL expiry above (computed at read time), this writes `expired` to the database row, so it's durable and visible to anyone else reading the request.

`200` → the updated object, same shape as `GET`.

`400` if the request is not currently `pending` (already `paid`, `partial`, or already `expired`). `404` if the id doesn't exist or belongs to another merchant.

---

### `GET /balance`
Auth required. Returns the merchant's balances wrapped in an envelope that also advertises which assets the API supports.

`200` →
```json
{
  "supported_assets": ["XLM", "cNGN"],
  "balances": [
    {
      "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
      "asset": "XLM",
      "available": 100000000000,
      "pending": 0,
      "updated_at": "2026-08-13T14:15:34.520195Z"
    }
  ]
}
```

| Field | Type | Description |
|---|---|---|
| `supported_assets` | string[] | Every asset the API supports — currently at least `["XLM", "cNGN"]`. **Read this instead of hardcoding the asset list**: as new assets are added (e.g. USDC), clients that hardcode will miss them until they ship an update. |
| `balances` | object[] | One entry per asset the merchant has ever held, plus a synthesized zero entry for each supported asset with no row yet. |

Each item in `balances`:

| Field | Type | Description |
|---|---|---|
| `merchant_id` | string (UUID) | The merchant the balance belongs to. |
| `asset` | string | Asset code — `XLM`, `cNGN`, etc. |
| `available` | integer | Withdrawable amount, in stroops. |
| `pending` | integer | Detected but not yet confirmed, in stroops. In practice almost always `0` — deposits currently move to confirmed immediately (no confirmation-depth threshold yet). |
| `updated_at` | string (RFC 3339) \| null | `null` for a synthesized zero entry (no row exists yet). |
| `last_deposit_at` | string (RFC 3339) \| null | When the most recent confirmed deposit for this asset was credited. `null` until the first deposit arrives. Unlike `updated_at`, withdrawals and refunds don't move it — use it for "last deposit received" instead of calling `GET /transactions`. |

A brand-new merchant therefore sees a zero entry per supported asset rather than an empty list:

```json
{
  "supported_assets": ["XLM", "cNGN"],
  "balances": [
    { "merchant_id": "6a91d75c-…", "asset": "XLM",  "available": 0, "pending": 0, "updated_at": null, "last_deposit_at": null },
    { "merchant_id": "6a91d75c-…", "asset": "cNGN", "available": 0, "pending": 0, "updated_at": null, "last_deposit_at": null }
  ]
}
```

See [`docs/proposals/1247-balance-supported-assets.md`](docs/proposals/1247-balance-supported-assets.md).

### `GET /balances/supported-assets`
Auth required. The assets a merchant can be paid in, so a new merchant with no deposits yet knows what to request payment in (`GET /balance` only lists an asset once a deposit has arrived). The list is the same for every merchant. See [`docs/proposals/1621-supported-assets-endpoint.md`](docs/proposals/1621-supported-assets-endpoint.md).

`200` →
```json
[
  { "asset": "XLM",  "network": "stellar", "min_deposit_stroops": 10000000 },
  { "asset": "cNGN", "network": "stellar", "min_deposit_stroops": 10000000 }
]
```

| Field | Type | Description |
|---|---|---|
| `asset` | string | Asset code, as used in `asset` fields and filters elsewhere in the API. |
| `network` | string | Network the asset is held and received on. |
| `min_deposit_stroops` | integer | Smallest deposit worth sending, in stroops. |

### `GET /transactions`
Auth required. Detected incoming payments, newest first.

**Query parameters:**

| Parameter | Type | Default | Description |
|---|---|---|---|
| `limit` | integer | 50 | Page size, clamped 1–200. |
| `cursor` | string | — | Opaque keyset cursor from a previous page (see [Pagination](#pagination)). |
| `asset` | string | — | Exact match, e.g. `XLM` or `cNGN`. |
| `status` | string | — | `detected`, `verified`, `confirmed` or `failed`; anything else is `400 INVALID_PARAMETERS`. |
| `from` | ISO 8601 date (`YYYY-MM-DD`) | — | Start of the date range, inclusive (midnight UTC). |
| `to` | ISO 8601 date (`YYYY-MM-DD`) | — | End of the date range, inclusive (23:59:59 UTC). |

`from`/`to` filter on `created_at`, so `?from=2025-03-01&to=2025-03-31` returns exactly the deposits made in March 2025 — useful for period reconciliation without downloading the CSV export. Either bound may be sent alone (`from` only = "since", `to` only = "up to"). A malformed date, `from` after `to`, or a range wider than **366 days** returns `400 INVALID_PARAMETERS`.

All filters combine with each other and with pagination: keep sending the same `asset`/`status`/`from`/`to` alongside each `cursor`. The response is a page: `{ "data": [...], "next_cursor": ... }`, with `data` items like this:

**Supports `ETag`/`If-None-Match`.** Same as `GET /payment-requests` above — send the last `ETag` back as `If-None-Match` to get `304 Not Modified` when nothing changed.

`200` →
```json
[
  {
    "id": "f03857f3-b9e3-4bb4-99df-fdab11e69143",
    "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
    "wallet_id": "3087fc49-6b88-4778-b22d-410fef5e9915",
    "wallet_address": "GDDTPSD7BWERBIKVYXJY4KMBVFCUKNGJB2CS3DWBUUO3IB2CV7BZ5WSR",
    "tx_hash": "4b3dc2ebaa551509e55c00240222dff650e0013236471e170512ca992e2304dc",
    "amount_stroops": 25000000,
    "asset": "XLM",
    "network": "stellar",
    "status": "confirmed",
    "confirmations": 0,
    "payment_type": "deposit",
    "payment_request_id": "26b6e670-a8b1-471d-ab0f-773a9a318a6a",
    "created_at": "2026-08-13T13:54:20.123456Z",
    "updated_at": "2026-08-13T13:54:20.987654Z"
  }
]
```

`status` is one of `detected` → `verified` → `confirmed`, or `failed`. `tx_hash` is a real Stellar hash — link it to an explorer (`https://stellar.expert/explorer/testnet/tx/{tx_hash}`).

`payment_request_id` is the UUID of the payment request this deposit fulfilled, or `null` when the deposit was not linked to a payment request (e.g. a payment sent without the request's memo, or a `sweep`). Use it to reconcile a transaction against the invoice that triggered it without a separate `GET /payment-requests` lookup.

`payment_type` is `"deposit"` for a customer payment into the merchant's wallet, or `"sweep"` for an internal transfer that moves the balance to the platform's settlement wallet. Use this field to distinguish the two in reconciliation — sweeps reduce the custodial balance and are not customer revenue.

> `confirmations` is currently always `0` — the confirmation-depth threshold isn't implemented. Don't display it as meaningful.

---

### `POST /withdraw`
Auth required. Debits the merchant's balance and initiates a payout. For the fiat route, use the Paystack bank details. For an XLM route, send the target Stellar address instead.

```json
{ "amount_stroops": 500000000, "asset": "cNGN", "bank_code": "058", "account_number": "0123456789" }
```

```json
{ "amount_stroops": 25000000, "asset": "XLM", "destination_address": "GDDTPSD7BWERBIKVYXJY4KMBVFCUKNGJB2CS3DWBUUO3IB2CV7BZ5WSR" }
```

| Field | Required | Notes |
|---|---|---|
| `amount_stroops` | yes | Must be positive; for `cNGN`, it must be a whole multiple of `100000` (1 kobo) |
| `asset` | no | Defaults to `cNGN`; accepts `cNGN` or `XLM` |
| `bank_code` | conditional | Required for `cNGN`; not used for `XLM` |
| `account_number` | conditional | Required for `cNGN`; not used for `XLM` |
| `destination_address` | conditional | Required for `XLM`; a Stellar `G...` address to send to |
| `amount_stroops` | yes | Whole multiple of `100000` (1 kobo). Must be an **integer** (`int64`) — floats/strings return `400` `{ code: "INVALID_PARAMETERS", field: "amount_stroops" }`. |
| `asset` | no | Defaults to `cNGN`; **only cNGN is accepted** |
| `bank_code` | yes | Paystack bank code, e.g. `058` GTBank, `999992` OPay |
| `account_number` | yes | Exactly 10 digits (NUBAN) |

**Optional `Idempotency-Key` header.** Send a unique string (a UUID is fine) with the request and a retry carrying the same key returns the **original withdrawal unchanged** — same `id`, no second balance debit, no second Paystack transfer. Keys are scoped per merchant, so two merchants can use the same key without colliding. Omit the header and the call behaves exactly as before (every request creates a new withdrawal).

```bash
curl -X POST http://127.0.0.1:3000/withdraw \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: 8f14e45f-ceea-467a-9c1c-1b2f0a4d6e77" \
  -d '{"amount_stroops":500000000,"asset":"cNGN","bank_code":"058","account_number":"0123456789"}'
```

Generate a fresh key per logical withdrawal (not per HTTP attempt) and reuse it on retries — that's what makes a network retry safe.

`200` → a withdrawal object with `status`, `provider`, `provider_reference`.

Validation errors (`400`): `"insufficient available balance"`, `"withdrawals are only supported for the cNGN or XLM assets"`, `"amount_stroops must be a whole number of kobo"`, `"destination_address is required for XLM withdrawals"`, `"bank_code and account_number are required for cNGN withdrawals"`.
**Optional `Idempotency-Key` header.** Send a client-generated key (a UUID is fine) to make a retried request safe: resubmitting the same key returns the original withdrawal instead of creating a second one and debiting the balance twice. Without it, pressing "Withdraw" twice due to a slow network response can create two separate withdrawals. Max 255 characters; a header present but blank is treated the same as omitting it.

```
Idempotency-Key: 5b1c9e0a-2f3d-4b7a-9c1e-8a2d6f0b1c3d
```

Validation errors (`400`): `"insufficient available balance"`, `"withdrawals are only supported for the cNGN asset"`, `"amount_stroops must be a whole number of kobo"`, `"positive amount_stroops, bank_code, and a 10-digit account_number are required"`.

#### `502 Bad Gateway` — Paystack / payout provider failure

When the upstream payout provider (Paystack) rejects or fails the transfer, the API returns:

```json
{ "error": "<provider message>", "code": "PAYOUT_FAILED" }
```

**HTTP status:** `502 Bad Gateway`  
**Error code:** `PAYOUT_FAILED`

**What already happened server-side before this response:**

1. The merchant's available balance was debited.
2. A `withdrawals` row was inserted with `status: pending`.
3. The provider call failed.
4. The balance was **automatically refunded** and the row updated to `status: failed` with `failure_reason` set to the provider message.

**Frontend / client guidance — do NOT retry this request.**

- Do **not** auto-retry `POST /withdraw` on `502` / `PAYOUT_FAILED`. The withdrawal attempt is already persisted; a blind retry creates a second debit → provider call → refund cycle and a second failed audit row.
- Do **not** poll waiting for this attempt to flip to `completed` — it is already `failed`. Listing `GET /withdrawals` will show the failed row with `failure_reason`.
- Show the human-readable `error` string (it carries the provider's own wording).
- If the user wants to try again, they must explicitly start a **new** withdrawal (new `POST /withdraw` after fixing bank details / waiting for funding / etc.).

> **Payouts do not currently complete in production.** The Paystack integration is real, but Aframp's Paystack balance is unfunded, so live calls often return `502` with *"Your balance is not enough to fulfil this request."* That is still a `PAYOUT_FAILED` — same no-retry rules. Paystack's own minimum transfer is ₦50 = `500000000` stroops.

### `GET /withdrawals`
Auth required. Newest first. Query: `?limit=` (default 50, clamped 1–200), `?cursor=` (see [Pagination](#pagination)), and `?idempotency_key=`.

When `idempotency_key` is set, the endpoint returns the single withdrawal created with that key (the same object shape as a list item) wrapped in a page, or an empty `data` array when the key was never used — it returns `200`, never `404`. This lets a client that lost the `id` from the `POST /withdraw` response recover the row using the key it originally provided. Without it, the full merchant list is returned as before.

`200` → a page, `{ "data": [...], "next_cursor": ... }`, with `data` items like:
```json
[
  {
    "id": "4d8513ce-1ba4-47d8-be93-f079f18a1c71",
    "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
    "amount_stroops": 500000000,
    "asset": "cNGN",
    "status": "failed",
    "provider": null,
    "provider_reference": null,
    "bank_code": "999992",
    "account_number": "****4250",
    "failure_reason": "Paystack error (HTTP 400 Bad Request): Your balance is not enough to fulfil this request",
    "created_at": "2026-08-13T17:10:50.729251Z",
    "updated_at": "2026-08-13T17:10:52.853489Z"
  }
]
```

`status` is `pending`, `processing`, `completed`, or `failed`. Show `failure_reason` on failed rows — it carries the provider's own wording.
`account_number` is always masked (`****1234` format) in API responses.

### `GET /withdrawals/{id}`
Auth required. Returns one withdrawal — the same object shape `POST /withdraw` and `GET /withdrawals` return.

Poll this to track a payout you just created, rather than re-reading the whole list and searching it:

```js
const { id } = await post("/withdraw", { amount_stroops, bank_code, account_number });
const poll = setInterval(async () => {
  const w = await get(`/withdrawals/${id}`);
  if (w.status === "completed" || w.status === "failed") clearInterval(poll);
}, 3000);
```

`404` if the id doesn't exist **or** belongs to another merchant — the two are deliberately indistinguishable, so guessing ids reveals nothing.

### `GET /withdrawals/{id}`
Auth required. Fetches a single withdrawal so a merchant can poll status without listing every withdrawal. Scoped to the authenticated merchant — another merchant's withdrawal id returns `404`.

`200` → the same withdrawal object shape as `GET /withdrawals`. `404` → `{ "error": "withdrawal not found" }`.

---

## Building the POS flow

The core merchant loop:

1. `POST /payment-requests` with the amount → get `id` and `sep7_uri`
2. Render `sep7_uri` as a QR code; show the amount and a countdown to `expires_at`
3. Poll `GET /payment-requests/{id}/status` every 3–5s (prefer over the full object)
4. On `status: "paid"` → show "Payment received"; on `"expired"` → offer to regenerate

```js
async function waitForPayment(id, { signal } = {}) {
  while (!signal?.aborted) {
    const res = await fetch(`${API}/payment-requests/${id}/status`, { signal });
    if (!res.ok) throw new Error(`lookup failed: ${res.status}`);
    const pr = await res.json();
    if (pr.status !== 'pending') return pr;      // 'paid' or 'expired'
    await new Promise((r) => setTimeout(r, 4000));
  }
}
```

Note step 3 needs no auth token, so a customer-facing payment page can use it directly.

---

## Admin access

Admin routes (`/admin/*`) require the `is_admin` flag on the user row. There is no self-service way to become an admin — set it directly in Postgres:

```sql
UPDATE users SET is_admin = true WHERE email = 'you@example.com';
```

The `is_admin` flag is baked into the JWT at login, so **re-login after flipping it** — outstanding tokens keep their original value for up to 24h. Then open `/admin` in a browser and sign in with that account.

Beyond the flag itself, admin data is split by `users.admin_role` into financial and personal-data slices — see **Admin role model** below and [`docs/admin-roles.md`](docs/admin-roles.md) for the full matrix.

### Known limitation: OTP-enabled admin accounts

The `/admin` dashboard's login form uses the old one-step `/login` flow. If the admin account has a `phone_number` set, `/login` now returns an OTP challenge instead of a session, and the dashboard has no code-entry step — it will appear to silently fail to log in.

**Options:**

1. **Keep the admin account phone-less.** An account without a `phone_number` still goes through the legacy single-step `/login` path. This is the simplest workaround today.

2. **Use `curl` / Postman to drive the two-step flow and paste the cookie manually:**

   ```bash
   # Step 1 — get the challenge id
   CHALLENGE=$(curl -sS -X POST http://127.0.0.1:3000/login \
     -H "Content-Type: application/json" \
     -d '{"email":"admin@example.com","password":"your-password"}' \
     | python3 -c "import sys,json; print(json.load(sys.stdin)['challenge_id'])")

   # Step 2 — read the OTP from cargo run output (OTP_PROVIDER=mock) or SMS, then verify
   TOKEN=$(curl -sS -X POST http://127.0.0.1:3000/verify-otp \
     -H "Content-Type: application/json" \
     -d "{\"challenge_id\":\"$CHALLENGE\",\"code\":\"YOUR_OTP_CODE\"}" \
     | python3 -c "import sys,json; print(json.load(sys.stdin)['token'])")

   echo "Token: $TOKEN"
   # Use as: curl ... -H "Authorization: Bearer $TOKEN"
   # Or in the browser: DevTools → Application → Cookies → set aframp_session to $TOKEN
   ```

3. **The dashboard now handles the OTP step inline** — if `/login` returns a `challenge_id`, a code-entry form is shown automatically (see the updated `admin_dashboard.html`).

### `GET /admin/users`

Admin only (`is_admin`). Lists users with cursor pagination, newest first.

**Query parameters:**

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `q` | string | — | Optional search term for operator lookups. See semantics below. |
| `limit` | integer | 50 | Page size, clamped 1–200. |
| `cursor` | string | — | Opaque keyset cursor from a previous page. |

**Search semantics (`q`):**

- Leading/trailing whitespace is trimmed; an empty or whitespace-only `q` is treated as absent (no filter).
- If `q` contains `@`, it is matched as an **email prefix** (case-insensitive), e.g. `q=alice@example.com` or `q=alice@ex`.
- Otherwise `q` is normalized as a Nigerian phone number and matched against the stored E.164 number — an **exact** match on the normalized form, plus a **prefix** match on the digits, so `q=0801112` and `q=+234801112` both find `+2348011122233`.
- A `q` that is neither a plausible email prefix nor a parseable phone fragment returns `400 INVALID_PARAMETERS` with `field: "q"` rather than silently returning every user.

Search combines with pagination: keep sending the same `q` alongside each `cursor`.

`200` → `{ "data": [ ...user objects... ], "next_cursor": "<token>" | null }`, where each user object is the same shape `GET /me` returns (minus the merchant fields): `user_id`, `email`, `name`, `phone_number`, `phone_verified`, `is_admin`, `created_at`.

Errors: `400 INVALID_PARAMETERS` for a malformed `q` or `cursor`; `403 FORBIDDEN` for a non-admin caller.

### `GET /admin/payments/{id}`

Admin only, with financials access (`super_admin` or `finance`). Reads one payment by its UUID, so a specific deposit can be looked up without paging through `GET /admin/transactions`.

`200` → the same object as a `GET /admin/transactions` row: `id`, `merchant_id`, `merchant_name`, `wallet_address`, `tx_hash`, `amount_stroops`, `asset`, `network`, `status`, `confirmations`, `created_at`, `updated_at`, `flagged`.

Errors: `400` if `id` is not a valid UUID; `403 FORBIDDEN` for a non-admin caller or an admin without financials access; `404 PAYMENT_NOT_FOUND` if no payment has this id.

### `GET /admin/webhooks/health`

Admin only (admin bearer token or admin session cookie; roles `super_admin` and `support`). Lists merchants whose webhook endpoint looks unreachable, so the operator can alert them before they silently miss `payment.confirmed` notifications.

OpenAPI: `paths./admin/webhooks/health` → `get`; row schema `components.schemas.AdminWebhookHealthRow`.

**Request:** no body and no query parameters.

A merchant is listed when its **most recent deliveries** in `webhook_deliveries` are a run of `status = 'failed'` rows at or above the consecutive-failure threshold (default `5`; counting back from the latest delivery, a single successful delivery resets the streak). Healthy merchants are omitted rather than returned with a zero count. Rows are ordered by `consecutive_failures` descending, so the worst-off merchant comes first.

`200` → a JSON array of `AdminWebhookHealthRow` (empty when every merchant's webhook is healthy):
```json
[
  {
    "merchant_id": "6a91d75c-8c41-4fa5-b10b-6eb8cda8ac0a",
    "merchant_name": "Shop Name",
    "url": "https://merchant.example.com/webhooks/aframp",
    "consecutive_failures": 7,
    "last_failed_at": "2026-08-13T17:10:52.853489Z",
    "last_status_code": 503
  }
]
```

| Field | Type | Description |
|-------|------|-------------|
| `merchant_id` | string (UUID) | The affected merchant. |
| `merchant_name` | string | Display name for the admin dashboard. |
| `url` | string (URI) | The merchant's registered webhook URL that is failing. |
| `consecutive_failures` | integer (≥ 1) | Number of most recent deliveries that failed back to back. |
| `last_failed_at` | string (RFC 3339) | When the most recent failed delivery was attempted. |
| `last_status_code` | integer \| null | HTTP status the endpoint returned on the last attempt, or `null` if none (e.g. connection refused, timeout). |

This endpoint is read-only — it does not retry deliveries; a merchant's endpoint recovers on its own once it starts returning `2xx`.

| Status | Code | When |
|--------|------|------|
| `401` | `INVALID_CREDENTIALS` | Missing, malformed or expired token. |
| `403` | `FORBIDDEN` | Authenticated, but not an admin with access to merchant data. |

See [`docs/proposals/1484-webhook-health-check.md`](docs/proposals/1484-webhook-health-check.md).

### `GET /admin/overview`

Auth required (admin only — `403 FORBIDDEN` for a non-admin). Dashboard summary of platform-wide totals.

`200` →
```json
{
  "merchant_count": 42,
  "user_count": 57,
  "wallet_count": 31,
  "payment_count": 1284,
  "payment_total_stroops": 32100000000,
  "withdrawal_count": 96,
  "withdrawal_total_stroops": 4800000000
}
```

| Field | Type | Description |
|---|---|---|
| `merchant_count` | integer | Number of merchants on the platform. |
| `user_count` | integer | Number of user accounts. |
| `wallet_count` | integer | Number of provisioned wallets. Compare with `merchant_count` to see how many merchants have completed onboarding — a ratio below 1 means some merchants have not created a wallet yet. |
| `payment_count` | integer | Number of recorded payments. |
| `payment_total_stroops` | integer | Sum of payment amounts, in stroops. |
| `withdrawal_count` | integer | Number of withdrawals. |
| `withdrawal_total_stroops` | integer | Sum of withdrawal amounts, in stroops. |

See [`docs/proposals/1262-stellar-wallet-count.md`](docs/proposals/1262-stellar-wallet-count.md).

---

### `GET /analytics` *(proposed)*

> **Status:** proposed contract only — this endpoint is **not currently served** (`x-implementation-status: planned` in `openapi.yaml`). Use [`GET /analytics/payments`](#get-analyticspayments) for the implemented contract.

Auth required (bearer or session cookie), merchant-scoped: results only ever cover the caller's own merchant.

OpenAPI: `paths./analytics` → `get`; response schema `components.schemas.AnalyticsResponse`.

| Parameter | In | Required | Type | Description |
|-----------|----|----------|------|-------------|
| `period` | query | yes | `7d` \| `30d` \| `90d` | Look-back window, ending today (UTC). |

```
GET /analytics?period=7d
```

`200` →
```json
{
  "period": "7d",
  "daily": [
    {
      "date": "2026-08-13",
      "payment_count": 12,
      "volume_by_asset": { "XLM": 1250000000, "CNGN": 500000000 }
    }
  ],
  "total_paid_requests": 10,
  "success_rate": 0.8333
}
```

| Field | Type | Description |
|-------|------|-------------|
| `period` | string | The requested period, echoed back. |
| `daily` | array | One entry per UTC date in the period. |
| `daily[].date` | string (date) | UTC calendar date. |
| `daily[].payment_count` | integer (≥ 0) | Confirmed payments on that date. |
| `daily[].volume_by_asset` | object | Confirmed payment volume per asset code, in **stroops** (integers). |
| `total_paid_requests` | integer (≥ 0) | Payment requests created in the period that reached `paid`. |
| `success_rate` | number (0–1) | Paid requests divided by all requests created in the period. |

| Status | Code | When |
|--------|------|------|
| `400` | `INVALID_PARAMETERS` | `period` missing or not one of `7d`, `30d`, `90d`. |
| `401` | `INVALID_CREDENTIALS` | Missing or expired token. |

---

### `GET /analytics/payments`

Auth required. Returns daily confirmed-payment aggregates for the authenticated merchant.

**Query parameters:**

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `from` | ISO 8601 date (`YYYY-MM-DD`) | today − 29 days | Start date, inclusive (midnight UTC). |
| `to`   | ISO 8601 date (`YYYY-MM-DD`) | today           | End date, inclusive (23:59:59 UTC). |

The window may span at most **366 days**. A wider window returns `400 INVALID_PARAMETERS`.

**Filters:** Only `status = confirmed` payments are counted. In-flight payments (`detected`, `verified`) are excluded.

`200` → a sparse list of days that had at least one confirmed payment, ordered ascending, plus a per-asset `summary` over the whole window:

```json
{
  "from": "2026-09-19",
  "to": "2026-10-19",
  "data": [
    { "date": "2026-10-01", "count": 3, "total_stroops": 30000000, "asset": "XLM" },
    { "date": "2026-10-03", "count": 1, "total_stroops":  5000000, "asset": "XLM" },
    { "date": "2026-10-03", "count": 2, "total_stroops": 40000000, "asset": "cNGN" }
  ],
  "summary": [
    {
      "asset": "XLM",
      "count": 4,
      "total_stroops": 35000000,
      "days": [
        { "date": "2026-10-01", "count": 3, "total_stroops": 30000000 },
        { "date": "2026-10-03", "count": 1, "total_stroops":  5000000 }
      ]
    },
    {
      "asset": "cNGN",
      "count": 2,
      "total_stroops": 40000000,
      "days": [
        { "date": "2026-10-03", "count": 2, "total_stroops": 40000000 }
      ]
    }
  ]
}
```

Days with no confirmed payments are **omitted** from both `data` and `summary[].days` (sparse). Clients must fill date gaps themselves when rendering charts.

Each item in `data`:

| Field | Type | Description |
|-------|------|-------------|
| `date` | string (`YYYY-MM-DD`) | UTC calendar date of the bucket. |
| `count` | integer | Number of confirmed payments on this date for this asset. |
| `total_stroops` | integer | Sum of `amount_stroops` for all confirmed payments in this bucket. |
| `asset` | string | Asset code — `XLM`, `cNGN`, etc. |

Each item in `summary` (one per asset with at least one confirmed payment in the window, ordered by `asset`):

| Field | Type | Description |
|-------|------|-------------|
| `asset` | string | Asset code — `XLM`, `cNGN`, etc. |
| `count` | integer | Total confirmed payments for this asset across the whole window. |
| `total_stroops` | integer | Total `amount_stroops` for this asset across the whole window. |
| `days` | array | Per-day breakdown for this asset, ascending by `date`, same `{ date, count, total_stroops }` buckets as `data` minus the repeated `asset`. |

`summary` is always an **array, never `null`** — a window with no confirmed payments returns `"data": []` and `"summary": []`. See [`docs/proposals/1494-analytics-payments-summary.md`](docs/proposals/1494-analytics-payments-summary.md).

**Error responses:**

| Status | Code | When |
|--------|------|------|
| `400` | `INVALID_PARAMETERS` | Malformed date, `from` after `to`, or window > 366 days. |
| `401` | `INVALID_CREDENTIALS` | Missing or expired token. |

---

### `GET /analytics/payments/summary`
Auth required. Confirmed payment totals for a date range, rolled up per asset. Takes the same `from` / `to` query parameters (inclusive `YYYY-MM-DD`, UTC), defaults, and 366-day limit as `GET /analytics/payments`.

```json
{
  "from": "2026-09-19",
  "to": "2026-10-19",
  "count": 6,
  "assets": [
    {
      "asset": "cNGN",
      "total_stroops": 70000000,
      "count": 2,
      "days": [{ "date": "2026-10-02", "total_stroops": 70000000, "count": 2 }]
    },
    {
      "asset": "XLM",
      "total_stroops": 35000000,
      "count": 4,
      "days": [
        { "date": "2026-10-01", "total_stroops": 30000000, "count": 3 },
        { "date": "2026-10-03", "total_stroops": 5000000, "count": 1 }
      ]
    }
  ]
}
```

| Field | Type | Description |
|-------|------|-------------|
| `count` | integer | Confirmed payments in the window, across every asset. |
| `assets` | array | One entry per asset with at least one confirmed payment, largest `total_stroops` first. Always an array — `[]` when the window is empty. |
| `assets[].total_stroops` | integer | Confirmed volume for that asset. Volume is only given per asset because amounts in different assets can't be added together. |
| `assets[].days` | array | Days with at least one confirmed payment for that asset, ascending by `date`. |

Errors are the same as `GET /analytics/payments`.

---

## Not available yet

Worth knowing before you design around them:

- **No websockets / SSE.** Payment status is poll-only.
- **Sessions end after 7 days.** `POST /auth/refresh` extends a session up to 7 days from the original login; after that it's a re-login.
- **No token revocation.** `POST /logout` clears the browser's cookie; it cannot invalidate a JWT that has already been copied somewhere else.
- **No rate limiting on the password check itself.** OTP sends are throttled (60s cooldown, 5/hour per phone), but nothing yet stops repeated wrong-password guesses against `/login` before it ever gets to that step.
- **No cancel/delete on payment requests.** They can only expire naturally.
- **`DELETE /payment-requests/{id}`** soft-cancels a request (sets `cancelled_at`). CORS allows `GET`/`POST`/`DELETE`.
- **Legacy analytics endpoint** (`GET /analytics?period=7d|30d|90d`) is a proposed contract only and is not currently served. See `GET /analytics/payments` for the implemented contract.
- **cNGN QR codes**, pending a real issuer address.
- **Completed payouts**, pending funding (see `PRD.md` §9.1).

## Caching (`GET /payment-requests`)

Responses carry a weak `ETag` and `Cache-Control: private, no-cache`. Send the ETag back as `If-None-Match`; if nothing changed the server returns `304 Not Modified` with no body.

The ETag is derived from one cheap aggregate over the merchant's payment requests, computed **before** the page query runs, so a `304` skips the page query and JSON serialisation as well as the bandwidth (`docs/proposals/1446-cheap-etag-payment-requests.md`, #1605). It is built from:

- the latest `updated_at` across the merchant's requests (bumped on create, expire, cancel and payment),
- the latest `cancelled_at`,
- the number of requests (so a hard delete by the cleanup job changes it),
- the number of `pending` requests whose `expires_at` has passed (expiry is computed at read time, so a request lapsing changes the response without changing the row),
- a hash of the query parameters (`limit`, `cursor`, `include_cancelled`, `status`), so each page and filter has its own ETag.

The tag is weak (`W/"…"`) because it describes the data, not the exact response bytes. Any change to the merchant's requests changes the ETag for every page, so a `304` is never served for stale data; at worst a page whose rows didn't change is re-sent in full.

```js
let etag = null;
const res = await fetch(`${API}/payment-requests?limit=50`, {
  headers: { Authorization: `Bearer ${token}`, ...(etag && { 'If-None-Match': etag }) },
});
if (res.status === 304) { /* keep the list you already have */ }
else { etag = res.headers.get('ETag'); render(await res.json()); }
```

## Webhook delivery timing

Merchant webhooks are retried up to 5 attempts with exponential backoff (1s, 2s, 4s, 8s). Worst-case time from first attempt to final failure is ~15 seconds plus per-request timeouts. Receivers should respond `2xx` quickly and process asynchronously. Pending retries are persisted to `webhook_retry_queue` before each backoff wait and drained by a background worker at startup, so a deploy or crash no longer drops events that were inside the retry window. See `docs/proposals/1447-persistent-webhook-retry-queue.md`.

## Registering merchant webhooks

### `POST /webhooks`
Auth required. Registers a URL to receive this merchant's outbound events (`payment.confirmed`), delivered signed with `X-Aframp-Signature` (HMAC-SHA256 of the raw body with `WEBHOOK_SECRET`). Body: `{ "url": "https://…" }`. The URL must be absolute `http`/`https` and must not point at localhost or a private/internal address (checked at registration and again at delivery). Registering the same URL twice for the **same merchant** returns `409`.

> **Use merchant-specific webhook URLs.** Uniqueness is enforced per merchant (`UNIQUE (merchant_id, url)`), not globally — two different merchants may register the same URL (e.g. two shops on one shared-hosting platform). That is intentional so independent merchants cannot block each other, but it means a shared endpoint receives each merchant's own event bodies; a compromised shared endpoint is a cross-merchant leak. The backend logs a warning when a second merchant registers an already-used URL. Give every merchant its own webhook path.

### `GET /webhooks`
Auth required. The merchant's own registered webhooks, paginated with a `limit`/opaque `cursor` keyset (defaults to 50, capped at 100) — same `data`/`next_cursor`/`has_more` page shape as the other list endpoints.

## Admin role model

Admin access is two gates: the `is_admin` flag (checked against the database on every request, not just the JWT), then `users.admin_role`, which splits admin data into a financial slice (`/admin/overview`, `/admin/transactions`, `/admin/withdrawals`, `/admin/payment-requests`) and a personal-data slice (`/admin/users`, `/admin/merchants`, `/admin/wallets`, `/admin/webhooks/health`). A `finance` admin reading a personal-data route — or a `support` admin reading a financial route such as `GET /admin/transactions` — gets `403 FORBIDDEN`; admins with no role recorded keep full access. The full matrix, assignment examples and the route/guard table live in `docs/admin-roles.md`.

Merchant webhooks are attempted up to 5 times, with exponential backoff and jitter between attempts. Receivers should respond `2xx` quickly and process asynchronously.

| Setting | Value |
|---|---|
| Max attempts | 5 (the first delivery plus 4 retries) |
| Base wait before the first retry | 1s, doubling: 1s, 2s, 4s, 8s |
| Jitter | each wait is scaled by a random factor between 0.75 and 1.25 (±25%), drawn separately for every wait |
| Max wait | 60s before jitter, so no single wait exceeds 75s whatever the attempt count |

Jitter exists so that deliveries which failed together (for example during an outage of your endpoint) do not all retry at the same instant once it recovers. With the defaults the waits are therefore 0.75–1.25s, 1.5–2.5s, 3–5s and 6–10s. Worst-case time from the first attempt to the final failure is ~18.75 seconds plus per-request timeouts, up from ~15 before jitter. See `docs/proposals/1447-persistent-webhook-retry-queue.md`.

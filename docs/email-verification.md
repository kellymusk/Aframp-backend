# Email verification

Issue #1232 added email verification (migration `0029_email_verification.sql`).
This page describes how it works today, as implemented in
`src/services/email_verification.rs` and `src/api/auth.rs`.

## Why

Signup confirms the phone number with an OTP, but nothing confirms the email
address, so a typo means the merchant silently loses every transactional email.
A tokenised link confirms the address out of band.

## The flow

1. **Signup.** Completing the signup OTP challenge creates the account with
   `users.email_verified = false`.
2. **Request a link.** The signed-in user calls `POST /verify-email/resend`.
   The server generates a random 256-bit token, stores only its SHA-256 hash in
   `users.email_verification_token` with `email_verification_expires_at` set
   24 hours ahead (`TOKEN_TTL_HOURS`), and returns `200 { "sent": true }`.
   Each request **replaces** the previous token, so only the newest link works.
3. **Click the link.** `GET /verify-email?token=<token>` needs no session: the
   token is the proof. A live token sets `email_verified = true` and clears the
   token and its expiry in the same statement.

No transactional email provider is wired into the backend yet.
`send_verification_email` only logs that a link was issued; it never logs the
token or the address, which is PII. Until a provider is added the link has to be
delivered some other way.

## Responses

| Request | Result |
|---|---|
| Live token | `200 { "email_verified": true }` |
| Token used a second time | `400 INVALID_PARAMETERS`, "invalid or expired email verification token" |
| Token past its 24 hours | the same `400` |
| Unknown or replaced token | the same `400` |
| Empty `token` | `400` with `field: "token"` |
| `POST /verify-email/resend` without a session | `401` |

Used, expired and unknown tokens return the same `400` on purpose: a caller
cannot tell them apart, so the endpoint cannot be used to probe which tokens
exist. A rejected token never changes the account. Reusing a link does not undo
the first verification, and an expired link leaves `email_verified = false`.

## Account state between signup and verification

* `email_verified` is `false` from signup until a live link is used.
* Issuing a link does not verify the account; only consuming one does.
* An expired link can be recovered from by calling `POST /verify-email/resend`.
* No endpoint is gated on `email_verified` today. An unverified account has the
  same access as a verified one. If actions should require a verified email,
  that restriction does not exist yet and needs to be added to the handlers.

## Tests

`tests/email_verification.rs` covers the single-use token, an unknown token, a
link used twice, an expired link, resend replacing the old token, and the
account state between signup and verification.

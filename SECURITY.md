# Security Policy

Aframp handles real Stellar secret seeds, Paystack API keys, and Nigerian customer and merchant financial data. We take reports of vulnerabilities seriously and appreciate researchers who disclose them responsibly.

## Supported versions

Aframp is in active MVP development and has no tagged releases yet. Only the latest code on the default branch receives security fixes.

| Version | Supported |
|---|---|
| `0.1.x` (latest `master`) | Yes |
| Older commits and forks | No |

## Personal information in application logs

Application logs must not contain raw personal information or complete
third-party response payloads. In particular, do not log merchant or customer
email addresses, phone numbers, names, account numbers, or payment-provider
response bodies. Use stable error codes and opaque entity identifiers when
diagnostic context is needed. Redact or omit sensitive values before passing
them to tracing fields; production log scrubbing is defense in depth, not a
replacement for safe logging at the source.

## Admin dashboard response headers

The `/admin` HTML response must include a Content-Security-Policy that limits
resources to the application origin, disables plugins with `object-src 'none'`,
and prevents framing with `frame-ancestors 'none'`. The dashboard's single
inline script is allowed by its SHA-256 hash, computed at compile time (see
[`docs/SECURITY.md`](docs/SECURITY.md#admin-dashboard-content-security-policy)).
Do not use `'unsafe-inline'` in `script-src`. The response must also include
`X-Frame-Options: DENY` and `X-Content-Type-Options: nosniff`.
It is sent with `Cache-Control: no-store` so a proxy or CDN never serves a
stale copy of the inline script after a fix ships (see `docs/SECURITY.md`).

## HSTS (Strict-Transport-Security)

Production responses must include:

```
Strict-Transport-Security: max-age=31536000; includeSubDomains
```

The backend emits this header when running in production (`APP_ENV=production`,
or `COOKIE_SECURE=true`). The TLS-terminating reverse proxy (Caddy/nginx) may
also set it; see `DEPLOY.md` for proxy configuration. HSTS must never be enabled
for plain-HTTP development hosts, because it pins browsers to HTTPS for the
host and would break local development.

## Reporting a vulnerability

**Do not open a public issue, pull request, or discussion for a security problem.**

Report it privately through GitHub's private vulnerability reporting:

1. Go to the repository's **Security** tab.
2. Click **Report a vulnerability** (or open [a new advisory](https://github.com/kellymusk/Aframp-backend/security/advisories/new) directly).
3. Fill in the advisory form.

Please include:

- The affected endpoint, file, or component
- Steps to reproduce, or a proof of concept
- The impact you believe it has (for example: fund loss, key exposure, account takeover, data leak)
- Any suggested fix, if you have one

Never include real secret seeds, API keys, or personal data belonging to anyone other than yourself in a report. Use testnet accounts and test keys wherever possible.

## What to expect

| Stage | Timeline |
|---|---|
| Acknowledgement of your report | Within 48 hours |
| Initial assessment and severity rating | Within 7 days |
| Fix developed and released | Within 90 days of the report |
| Public disclosure | After the fix ships, or 90 days after the report, whichever comes first |

We will keep you updated as the report moves through these stages. If a fix needs longer than 90 days, we will agree a revised disclosure date with you before that deadline passes. With your permission, we will credit you in the published advisory.

## Scope

In scope:

- This backend (`src/`, `migrations/`, `cloudflare/`, and deployment config in this repository)
- Handling of wallet secret seeds, JWTs, OTPs, and Paystack/Termii webhooks

Out of scope:

- Vulnerabilities in third-party services (Stellar, Horizon, Paystack, Termii, Cloudflare); report those to the vendor
- Denial-of-service through volumetric traffic
- Findings that require a compromised host or leaked production credentials

## Safe harbor

We will not pursue legal action against researchers who act in good faith under this policy: who avoid privacy violations, data destruction, and service disruption, only access data they need to demonstrate the issue, and give us reasonable time to fix it before any public disclosure.

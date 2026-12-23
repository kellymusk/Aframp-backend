# Admin role model (`/admin/*`)

This documents how access to the admin API is decided. The guard itself lives
in `src/auth/extractor.rs` (`AdminUser`, `AdminRole`), the routes in
`src/api/admin.rs`, and the tests that pin the matrix down in
`tests/admin_guard.rs` (#1646).

## Two gates, in order

1. **Is this an admin at all?** The JWT must carry the `is_admin` claim, and
   every admin request re-reads `users.is_admin` from the database, so
   revoking admin access takes effect on the very next request instead of
   when the token expires. A missing/invalid token answers `401
   INVALID_CREDENTIALS`; a valid token without the claim answers `403
   FORBIDDEN` on every `GET /admin/*` data route (including query-parameter
   variants such as `/admin/users?q=...`).
2. **Which slice of admin data may this admin see?** Decided by
   `users.admin_role`, also re-read per request, so a role change is
   immediate.

`GET /admin` itself is the static dashboard shell and is deliberately
unauthenticated; every JSON route under `/admin/*` is guarded.

## Roles

`users.admin_role` is a nullable text column (migration 0036) constrained to
the values below. `NULL` is allowed and meaningful: an admin from before
roles existed keeps full access rather than being locked out.

| Role          | May read                                        | May not read                                  |
|---------------|-------------------------------------------------|-----------------------------------------------|
| `super_admin` (or `NULL`) | everything                          | —                                             |
| `finance`     | money: `/admin/overview`, `/admin/transactions`, `/admin/withdrawals`, `/admin/payment-requests` | personal data: `/admin/users`, `/admin/merchants`, `/admin/wallets`, `/admin/webhooks/health` |
| `support`     | people: `/admin/users`, `/admin/merchants`, `/admin/wallets`, `/admin/webhooks/health` | financial data: `/admin/overview`, `/admin/transactions`, `/admin/withdrawals`, `/admin/payment-requests` |

The enforcement points are `AdminUser::require_financials()` and
`AdminUser::require_pii()`; a role that lacks the slice it needs gets
`403 FORBIDDEN` with `"this admin role cannot view financial data"` (or
`...personal data`), the same body shape a non-admin merchant token gets.

Roles are assigned directly in Postgres — there is no self-service or API
path, exactly like `is_admin`:

```sql
UPDATE users SET admin_role = 'finance' WHERE email = 'ops-money@example.com';
UPDATE users SET admin_role = 'support' WHERE email = 'ops-people@example.com';
```

Because the role is read from the database per request, no re-login is needed
after a role change (unlike `is_admin`, which is baked into the JWT at login).

## Route classification

| Route | Guard |
|---|---|
| `GET /admin/overview` | `require_financials` |
| `GET /admin/transactions` | `require_financials` |
| `GET /admin/withdrawals` | `require_financials` |
| `GET /admin/payment-requests` | `require_financials` |
| `GET /admin/users` | `require_pii` |
| `GET /admin/merchants` | `require_pii` |
| `GET /admin/wallets` | `require_pii` |
| `GET /admin/webhooks/health` | `require_pii` |

Adding an admin route means choosing a guard (or adding a new role) and adding
the route to `ADMIN_DATA_ROUTES`/`ADMIN_LIST_ROUTES` in `tests/admin_guard.rs`
— the test file refuses to let a route exist in one sweep but not the other.

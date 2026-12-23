# ADR-005: Account deletion is an anonymizing soft delete that also removes API keys

**Status:** Accepted (the API-key deletion step is not implemented yet, see
[Follow-up](#follow-up))  
**Date:** 2026-12-21  
**Deciders:** Core team

---

## Context

`DELETE /me` implements the right to erasure (GDPR / NDPA). Two requirements
pull in opposite directions:

- Personal data must go: email, name, phone number and the credentials that
  could be used to sign back in.
- Financial records (payments, payment requests, withdrawals, wallets,
  balances) must stay, still linked to an owner, because they are the audit
  trail.

A hard `DELETE FROM users` would break those foreign keys or force the
financial rows to be deleted with it.

Credentials are the second concern. An account has several, and each has to
stop working when the account is deleted:

| Credential | Where it lives | How it stops working |
|---|---|---|
| Password | `users.password_hash` | Cleared; `login` also filters `deleted_at IS NULL` |
| JWTs | `revoked_tokens` | Every unexpired `jti` is inserted, and a deleted user fails the session check (`docs/SECURITY.md`) |
| Pending OTP challenges | `otp_challenges` | Removed (`API.md` § `DELETE /me`) |
| **API keys** | `api_keys` | See [Decision](#decision) |

## Decision

**Deletion is a soft delete that anonymizes in place.** `users::anonymize_and_delete`
(called by `api::me::delete`) sets `users.deleted_at` (migration
`0019_user_soft_delete.sql`) and erases personal data in place, as documented
in `API.md` (`DELETE /me`) and pinned by
`delete_me_anonymizes_the_account_and_revokes_its_tokens` in
`tests/profile_flow.rs`:

- email becomes `deleted-<id>@deleted.invalid`
- name becomes "Deleted user"
- phone number and password hash are cleared
- pending OTP challenges are removed
- every outstanding token is revoked, including for `/auth/refresh`

Payments, payment requests, withdrawals, wallets and balances are kept and stay
linked to the anonymized account.

**API keys are deleted, not just ignored.** Two layers protect the account:

1. **Authentication gate (already in place).** `api_keys::authenticate` joins
   `users` and requires `u.deleted_at IS NULL`, so a key belonging to a deleted
   account never authenticates. `tests/api_keys_flow.rs`
   (`api_key_stops_working_after_account_deletion`) pins this.
2. **Row deletion (this ADR).** Erasure also runs

   ```sql
   DELETE FROM api_keys
    WHERE merchant_id IN (SELECT id FROM merchants WHERE user_id = $1);
   ```

   Run it in the same transaction as the anonymizing updates, so the account is
   either fully erased or not at all. No foreign key references `api_keys`
   (`migrations/0001_init.sql`), so the rows can go outright; leaving them behind as
   "revoked" entries would keep a hashed credential for an account that no
   longer exists, for no audit benefit.

Layer 1 is what guarantees the behaviour. Layer 2 is defence in depth: it
removes the dependency on a single join condition staying in place, and it
means a key can never be revived by a future change to that check.

## Alternatives considered

- **Hard delete the user.** Rejected: financial records need an owner.
- **Revoke instead of delete the keys** (`UPDATE api_keys SET revoked_at = now()`).
  Rejected: it keeps credential material (`secret_hash`) for an erased
  account and adds nothing the `deleted_at` gate does not already provide.
  Keys revoked individually via `DELETE /api-keys/{id}` keep using
  `revoked_at`, because that account is still live and the revoked row is
  useful context for it.
- **Only rely on the `deleted_at` join.** Rejected as the sole control for the
  reason above.

## Consequences

- An erased account has no usable credential of any kind and no credential
  hashes left in the database.
- Keeping the key deletion inside the erasure transaction means a failure
  part-way leaves the account untouched rather than half-erased.
- Anything new that issues a credential to a merchant (a future webhook secret,
  OAuth grant, ...) must be added to the table above and to this transaction.

## Follow-up

`src/` is outside the contributor sandbox on `dev-backend` (see
`CONTRIBUTING.md`), so the `DELETE FROM api_keys` statement has to be added to
`users::anonymize_and_delete` by a maintainer (issue #1617). The test that pins
it, `account_deletion_removes_the_api_key_rows` in `tests/api_keys_flow.rs`, is
committed with `#[ignore]` and should be enabled with that change.

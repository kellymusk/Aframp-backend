# ADR-005: Custodial wallet key rotation

**Status:** Accepted

## Decision

Wallet secrets remain encrypted with AES-256-GCM as described in
[`ADR-001`](./ADR-001-custodial-wallet-design.md). Rotate the encryption key
when an operator suspects exposure, on staff/offboarding events, or according
to the platform's scheduled secret-rotation policy. `src/rotate_key.rs` is the
only supported rotation procedure.

During a rotation, `WALLET_ENCRYPTION_KEY` is the old key and
`WALLET_ENCRYPTION_KEY_NEW` is the new key. Both keys are available only to the
one-shot rotation process (the application continues serving with the old key).
After every row is re-encrypted successfully, deploy with the new value as
`WALLET_ENCRYPTION_KEY`. This is the two-key overlap window; do not delete the
old key until verification and restart have completed.

## Failure handling and rollback

`reencrypt` fails closed when any ciphertext cannot be decrypted and the
rotation transaction is rolled back. Do not overwrite the old key or retry
with a guessed value. Investigate the wallet id from the operator logs, restore
the database backup if required, and correct the source data. If the new-key
deployment fails verification, restore the previous deployment and old key;
the old ciphertext remains available until the rotation transaction commits.

## Verification

Before and after rotation, record the count of wallet rows:

```sql
SELECT count(*) AS wallet_count FROM wallets WHERE secret_key_encrypted IS NOT NULL;
```

The post-rotation count must match the pre-rotation count. Run the application's
health check, then create/read a test wallet through the normal API path. Keep
the old key in a protected rollback location until these checks pass; then
revoke it from the deployment secret store.


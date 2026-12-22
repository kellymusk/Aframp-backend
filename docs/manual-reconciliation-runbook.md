# Runbook: payout succeeded but DB write failed

Triggered by the log line
`payout succeeded but recording it failed; withdrawal needs manual reconciliation`
from `create_withdrawal_idempotent()` in `src/services/withdrawals.rs`.

Paystack accepted the transfer, but the withdrawal row is still `pending` with
no `provider_reference`. **Do not refund the merchant** — the money has left.

## Failure-mode triage

- **Pre-commit failure:** no withdrawal was inserted and no balance was debited.
  This is a normal validation or insufficient-balance response; do not create a
  manual row or refund anything.
- **Post-commit Paystack failure:** the service marks the withdrawal `failed`
  and refunds the debit in one compensating transaction. Confirm the row and
  provider status before intervening; never issue a second refund.
- **Post-payout record failure:** use the steps below. The provider has accepted
  funds but the local row lacks its reference, so reconciliation must attach
  the reference rather than refunding the merchant.

## 1. Gather details from the log

Note `withdrawal_id`, `transfer_code` and `provider` from the log entry.

## 2. Confirm the transfer with Paystack

```bash
curl -s https://api.paystack.co/transfer/<transfer_code> \
  -H "Authorization: Bearer $PAYSTACK_SECRET_KEY"
```

If the code is lost, list recent transfers and match on amount/recipient/reference:

```bash
curl -s "https://api.paystack.co/transfer?perPage=100" \
  -H "Authorization: Bearer $PAYSTACK_SECRET_KEY"
```

Check `data.status` (`success`, `pending`, `failed`, `reversed`).

## 3. Update the withdrawal row

```sql
BEGIN;
SELECT id, status, provider_reference FROM withdrawals WHERE id = '<withdrawal_id>' FOR UPDATE;
UPDATE withdrawals
   SET provider_reference = '<transfer_code>'
 WHERE id = '<withdrawal_id>' AND status = 'pending' AND provider_reference IS NULL;
COMMIT;
```

With `provider_reference` set, the normal webhook/status flow settles the row.
If Paystack reports `failed`/`reversed`, leave the row for the standard failure
path (which refunds the balance) rather than refunding by hand.

## 4. Record the incident

Log the withdrawal id, transfer code and the action taken in the ops channel.
Link the incident to the withdrawal row and retain the provider response for
the audit trail. If the transfer is still `pending`, re-check it after the
provider's normal settlement window; if it is `failed` or `reversed`, use the
standard failure/refund path and record the reconciliation decision.

# Proposal: Add `payment_request_id` to the Transaction Response

**Issue:** #1509 — Enhancement: add `payment_request_id` to the deposit/transaction response when a payment request was fulfilled
**Category:** API – Feature
**Priority:** High
**Target Branch:** `dev-backend`
**Status:** Proposed

---

## Summary

When a deposit fulfils a payment request, `src/blockchain/worker.rs` → `process_deposit()` links the two records by calling `payment_requests::mark_paid(db, pr.id, payment.id)`. This association already exists in the database, but it is not exposed through the transaction API.

This proposal adds an optional, nullable `payment_request_id` field to the transaction response returned by `GET /transactions` and `GET /transactions/{id}`. The field is populated when the transaction is the deposit that fulfilled a payment request, and is `null` otherwise.

---

## Motivation

Merchants using the API for reconciliation currently cannot determine which payment request (invoice) a given transaction settled without performing a separate `GET /payment-requests` lookup and cross-referencing the results client-side. This has several drawbacks:

- **Extra round trips.** Reconciling a batch of transactions requires fetching payment requests separately and joining them in the client, increasing latency and API load.
- **Race conditions and ambiguity.** A client-side join relies on timestamps or amounts to correlate records, which is fragile when multiple payment requests share an amount or are settled close together.
- **Inconsistent data model.** The relationship is authoritative in the database (established by `mark_paid`), yet it is invisible to API consumers. Exposing it directly keeps the API aligned with the underlying model.

Adding `payment_request_id` to the transaction response makes reconciliation a single, deterministic lookup: a merchant can fetch transactions and immediately know which invoice each deposit settled.

---

## Proposed Change

### Response shape

Add a nullable `payment_request_id` field to the transaction object returned by:

- `GET /transactions` (each item in the list)
- `GET /transactions/{id}` (the single transaction object)

Example (single transaction):

```json
{
  "id": "txn_01HZX...",
  "status": "confirmed",
  "amount": "100.00",
  "currency": "USDT",
  "payment_request_id": "pr_01HZY...",
  "created_at": "2025-01-15T12:34:56Z"
}
```

When the transaction did not fulfil a payment request, the field is present with a `null` value:

```json
{
  "id": "txn_01HZX...",
  "status": "confirmed",
  "amount": "25.00",
  "currency": "USDT",
  "payment_request_id": null,
  "created_at": "2025-01-15T12:40:00Z"
}
```

### Semantics

- `payment_request_id` is the identifier of the payment request that this deposit fulfilled, as recorded by `payment_requests::mark_paid(db, pr.id, payment.id)` in `process_deposit()`.
- The field is `null` for transactions that are not the fulfilling deposit of any payment request (e.g., standalone deposits, withdrawals, or deposits that did not match a payment request).
- The value is immutable once set; it reflects the persisted link and is not recomputed at read time.

### Implementation notes (for maintainers)

The following source changes are **maintainer-owned** and are described here for planning purposes only; this proposal does not modify application source code:

1. **`src/api/transactions.rs`** — Extend the transaction response struct/serializer to include `payment_request_id: Option<String>` (or the appropriate ID type), populated from the stored link between the transaction and the payment request.
2. **Data access** — Ensure the query backing the transaction list and single-transaction endpoints can resolve the payment request link (e.g., via a join or a lookup on the payment request's `payment_id`/transaction reference).
3. **`src/blockchain/worker.rs` → `process_deposit()`** — No behavioral change is expected; the existing `mark_paid` call already persists the link. Confirm the link is queryable from the transaction side.

---

## Backward Compatibility

- **Additive, nullable field.** `payment_request_id` is a new optional field. Existing clients that do not read it are unaffected.
- **Always present, possibly `null`.** The field is included in every transaction object, with `null` when no payment request was fulfilled. Clients should treat `null` and absence equivalently, but the field will be present.
- **No breaking changes** to existing fields, status codes, or endpoint paths.
- **No migration required** for the API contract; the underlying relationship already exists in the database.

---

## Testing

A dedicated integration test, `tests/deposit_correlation_flow.rs`, will cover the end-to-end flow:

1. Create a payment request.
2. Simulate the deposit that fulfils it (exercising `process_deposit()` / `mark_paid`).
3. Call `GET /transactions/{id}` for the fulfilling transaction.
4. Assert the response includes the expected `payment_request_id`.

Additional coverage should verify that a transaction not tied to a payment request returns `payment_request_id: null`, and that the list endpoint (`GET /transactions`) includes the field for each item.

---

## Documentation

- **`API.md`** — Document the new `payment_request_id` field on the transaction response, including its nullable semantics and an example.
- **`openapi.yaml`** — Add `payment_request_id` (nullable string) to the transaction schema used by `GET /transactions` and `GET /transactions/{id}`.

---

## Ownership

Per the issue note, **source changes must be made by a maintainer**. This proposal, the accompanying test (`tests/deposit_correlation_flow.rs`), and the documentation updates (`API.md`, `openapi.yaml`) are prepared to support that work; the application source changes in `src/api/transactions.rs` (and any supporting data-access changes) are to be implemented and reviewed by a maintainer.

---

## Open Questions

- Should `payment_request_id` also be exposed on related webhook payloads for consistency? (Out of scope for this issue; can be tracked separately.)
- Is there a preferred ID type/format for `payment_request_id` in the response (e.g., prefixed string vs. UUID) to match existing conventions? Maintainer to confirm during implementation.
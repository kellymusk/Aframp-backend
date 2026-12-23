# Proposal: persistent retry queue for merchant webhooks (#1447)

## Problem
`deliver()` retries in-process with `tokio::time::sleep` (5 attempts, 1s base, doubling: 1+2+4+8 = 15s worst case). Each failing delivery holds a spawned task for ~15s, retries are lost on restart, and many failing endpoints pile up tasks.

## Proposal
- Add a `webhook_deliveries` table: `id, merchant_id, event, payload, attempt, next_attempt_at, status, last_error`.
- `deliver()` performs one attempt; on failure it records `next_attempt_at = now() + backoff(attempt)` and returns.
- A worker polls `SELECT ... WHERE status = 'pending' AND next_attempt_at <= now() FOR UPDATE SKIP LOCKED LIMIT n` and retries.
- After `max_attempts`, mark `failed` for operator inspection/replay.

## Benefits
No long-lived tasks, retries survive restarts, backoff can extend to minutes/hours, and delivery history is auditable.

## Implementation status: implemented (#1649)

Deliveries were already persisted in `webhook_deliveries` (migration 0027);
what was missing was persisting *pending retries*, so the remaining gap is
closed as follows:

- **`webhook_retry_queue`** (migration `0044_webhook_retry_queue.sql`) holds
  one row per delivery that still owes at least one attempt:
  `id, webhook_id, delivery_id (unique), event_type, payload, attempt,
  next_retry_at, created_at`. The table is normally empty.
- `deliver()` (`src/services/merchant_webhooks.rs`) still runs its in-process
  exponential backoff loop, but before waiting for the next attempt it upserts
  a queue row carrying the payload, the attempt number and a
  backoff-scheduled `next_retry_at`. The row is deleted when the delivery
  resolves (`delivered` or `failed`).
- `drain_retry_queue()` claims due rows oldest-first with
  `FOR UPDATE SKIP LOCKED` (so concurrent drains cannot double-deliver),
  performs one attempt per row, and either resolves the delivery or reschedules
  the row one backoff step later, marking it `failed` once `max_attempts` is
  reached.
- `spawn_webhook_retry_worker()` is spawned at startup (`src/main.rs`) and
  drains the queue once per second, so retries persisted by a previous process
  are completed after a deploy or crash.
- Verified by `queued_retries_survive_a_simulated_process_restart` in
  `tests/merchant_webhook_flow.rs`: a queue row left behind (a delivery that
  had failed once) is delivered by a drain, recorded as attempt 2, and leaves
  the queue empty.

Deliberately not changed: the delivery row remains the audit history and the
retry queue holds only in-flight intent, so operator tooling (`GET
/admin/webhooks/health`, replay) keeps reading `webhook_deliveries`.

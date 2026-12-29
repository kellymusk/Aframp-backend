-- #1447 / #1649: persist the merchant-webhook retry queue so pending retries
-- survive a process restart (deploy or crash) instead of being lost with the
-- in-memory `tokio::time::sleep` loop.
--
-- One row per delivery that still owes at least one attempt. The row is
-- written before a retry waits and deleted once the delivery reaches
-- `delivered` or `failed`, so the table is normally empty and only holds
-- in-flight retries.

CREATE TABLE webhook_retry_queue (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  webhook_id UUID NOT NULL REFERENCES merchant_webhooks(id) ON DELETE CASCADE,
  delivery_id UUID NOT NULL UNIQUE REFERENCES webhook_deliveries(id) ON DELETE CASCADE,
  event_type TEXT NOT NULL,
  payload TEXT NOT NULL,
  attempt INT NOT NULL DEFAULT 1,
  next_retry_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Uniqueness is on `delivery_id`: one queued retry per delivery, so the
-- in-process loop can upsert its pending attempt without duplicating rows.
CREATE UNIQUE INDEX idx_webhook_retry_queue_delivery
    ON webhook_retry_queue (delivery_id);

-- The drain query (`drain_retry_queue`) picks rows whose `next_retry_at` has
-- passed, oldest first; this partial index keeps that scan cheap.
CREATE INDEX idx_webhook_retry_queue_due
    ON webhook_retry_queue (next_retry_at);

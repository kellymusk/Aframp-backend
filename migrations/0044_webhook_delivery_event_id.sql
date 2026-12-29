-- Stable outbound event identity. A payment event is one logical delivery
-- per registered endpoint even when the confirmation worker retries dispatch.
ALTER TABLE webhook_deliveries ADD COLUMN IF NOT EXISTS event_id TEXT;

-- Existing rows predate the identity column. Their body hash is deterministic
-- and lets the unique index protect them without changing their history.
UPDATE webhook_deliveries
   SET event_id = md5(event_type || ':' || payload)
 WHERE event_id IS NULL;

CREATE UNIQUE INDEX IF NOT EXISTS webhook_deliveries_event_identity
    ON webhook_deliveries (webhook_id, event_type, event_id)
    WHERE event_id IS NOT NULL;

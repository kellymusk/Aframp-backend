-- Keyset pagination for `GET /webhooks` (#1594) filters on `merchant_id` and
-- compares `(created_at, id)` against the decoded cursor, ordering by the
-- same columns. This index serves both the filter and the ordering, so each
-- page is a single index range scan.
CREATE INDEX IF NOT EXISTS idx_merchant_webhooks_merchant_cursor
    ON merchant_webhooks (merchant_id, created_at, id);

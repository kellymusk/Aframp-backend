-- Keeps the cheap ETag aggregate for `GET /payment-requests`
-- (MAX(updated_at) per merchant, #1446 / #1605) an index scan instead of a
-- walk over every row the merchant owns.
CREATE INDEX IF NOT EXISTS idx_payment_requests_merchant_updated_at
  ON payment_requests (merchant_id, updated_at);

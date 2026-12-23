-- #1648: idempotency key support for POST /payment-requests, mirroring the
-- withdrawals pattern from migration 0014. A client may send an optional
-- `Idempotency-Key` header; a retry carrying the same key must return the
-- originally created payment request instead of minting a second one (with a
-- second memo/QR code) for the same order.

ALTER TABLE payment_requests
    ADD COLUMN idempotency_key TEXT;

-- Uniqueness is per merchant, and only enforced when a key was supplied:
-- multiple NULL keys never conflict (SQL semantics), so requests without a
-- key behave exactly as before.
CREATE UNIQUE INDEX idx_payment_requests_merchant_idempotency_key
    ON payment_requests (merchant_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

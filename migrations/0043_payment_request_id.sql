ALTER TABLE payments
    ADD COLUMN IF NOT EXISTS payment_request_id UUID REFERENCES payment_requests(id);

CREATE INDEX IF NOT EXISTS payments_payment_request_id_idx
    ON payments (payment_request_id);

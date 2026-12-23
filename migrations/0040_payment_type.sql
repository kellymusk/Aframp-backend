-- #1464 / #1591: distinguish customer deposits from internal settlement
-- sweeps. `record_sweep()` writes 'sweep' explicitly; every other insert
-- (customer deposits) gets the default, so existing rows read as 'deposit'.
ALTER TABLE payments
    ADD COLUMN IF NOT EXISTS payment_type TEXT NOT NULL DEFAULT 'deposit';

ALTER TABLE payments DROP CONSTRAINT IF EXISTS payments_payment_type_check;
ALTER TABLE payments
    ADD CONSTRAINT payments_payment_type_check
    CHECK (payment_type IN ('deposit', 'sweep'));

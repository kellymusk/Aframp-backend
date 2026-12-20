ALTER TABLE payments ADD COLUMN confirmed_at TIMESTAMPTZ;

UPDATE payments SET confirmed_at = updated_at WHERE status = 'confirmed' AND confirmed_at IS NULL;
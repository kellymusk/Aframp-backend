CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_payments_status_verified_detected
    ON payments (status)
    WHERE status IN ('verified', 'detected');
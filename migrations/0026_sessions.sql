-- 0026_sessions.sql
-- Track issued JWT sessions (JTIs) per merchant so users can list and
-- selectively revoke active sessions via GET /me/sessions and
-- DELETE /me/sessions/{jti}.

CREATE TABLE IF NOT EXISTS sessions (
    id UUID PRIMARY KEY,
    merchant_id UUID NOT NULL,
    device TEXT,
    ip TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_sessions_merchant_revoked
    ON sessions (merchant_id, revoked_at);

CREATE INDEX IF NOT EXISTS idx_sessions_last_seen
    ON sessions (last_seen);
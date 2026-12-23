-- #1608: failed login attempts are persisted in the admin audit log so an
-- operator investigating a brute-force attack has a queryable record.
--
-- A failed login has no acting admin, so `admin_user_id` becomes optional.
-- The account that was targeted (when the email exists) goes in
-- `resource_type = 'users'` / `resource_id`, the client address in
-- `ip_address`, and why the attempt failed in `reason`.
ALTER TABLE admin_audit_log ALTER COLUMN admin_user_id DROP NOT NULL;
ALTER TABLE admin_audit_log ADD COLUMN IF NOT EXISTS reason TEXT;

CREATE INDEX IF NOT EXISTS admin_audit_log_action_created_idx
    ON admin_audit_log (action, created_at DESC, id DESC);

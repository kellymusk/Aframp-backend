-- Record the address observed when a merchant creates an API key. INET keeps
-- IPv4 and IPv6 values normalized for audit queries.
ALTER TABLE api_keys ADD COLUMN IF NOT EXISTS created_by_ip INET;

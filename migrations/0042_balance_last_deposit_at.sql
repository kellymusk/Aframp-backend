-- #1596 / proposal #1497: when the merchant last received a confirmed
-- deposit for this asset. Unlike `updated_at`, which every balance mutation
-- (withdrawals, refunds) touches, this only moves when a deposit is credited,
-- so `GET /balance` can answer "when did money last arrive?" without a
-- separate `GET /transactions` round-trip. NULL until the first deposit.
ALTER TABLE balances ADD COLUMN IF NOT EXISTS last_deposit_at TIMESTAMPTZ;

-- Backfill existing rows from the confirmed payments already recorded.
UPDATE balances b
   SET last_deposit_at = p.last_deposit_at
  FROM (
    SELECT merchant_id, asset, MAX(created_at) AS last_deposit_at
      FROM payments
     WHERE status = 'confirmed'
     GROUP BY merchant_id, asset
  ) p
 WHERE p.merchant_id = b.merchant_id
   AND p.asset = b.asset
   AND b.last_deposit_at IS NULL;

# Horizon Rate Limits

How the deposit worker behaves when Horizon returns `429 Too Many Requests`,
and how to configure it to stay under the limit.

**Source:** `src/blockchain/stellar.rs` (`StellarListener`)

## The limit

Horizon limits requests **per client IP address**. The default is
[3,600 requests per hour](https://developers.stellar.org/docs/data/apis/horizon/api-reference/structure/rate-limiting),
with a burst allowance of 100 in the
[Horizon source](https://github.com/stellar/stellar-horizon/blob/main/internal/flags.go).
Operators can change the hourly figure with `PER_HOUR_RATE_LIMIT` (`0` disables
it), so check your provider's actual limit.

The worker sends one request per wallet per poll cycle, except for wallets in
their unfunded backoff:

```
requests per hour ≈ polled wallets × 3600 / (STELLAR_POLL_INTERVAL_SECS + cycle duration)
```

At the default 60-second interval, about **60 wallets** use up the default
quota. Anything else calling Horizon from the same IP shares it.

## What the worker does on a 429

1. It reads `Retry-After`, as seconds or an HTTP date. A missing or unreadable
   header counts as 60 seconds; values are kept between 1 second and 1 hour.
2. It pauses **all** Horizon requests, not just the rejected wallet's, because
   the limit applies to the IP. Requests already in flight still finish.
3. If the pause fits within the cycle's allowance (30 seconds from its first
   wait), it sleeps, then retries the rejected wallet and carries on.
4. Otherwise it defers the remaining wallets and finishes the cycle, so deposits
   already fetched are credited without delay. Later cycles send nothing to
   Horizon until the pause ends.

Deposits are delayed, not lost: a deferred wallet keeps its cursor and resumes
from there. A 429 does not count towards the unfunded-wallet backoff. The pause
is held in memory, so a restart clears it.

## Log messages

| Message (level `warn`) | Meaning |
|---|---|
| `Horizon rate limit hit (429) — pausing requests…` | A pause started. Includes `retry_after_secs` and `poll_concurrency`. |
| `Horizon rate limit still active — wallets deferred to a later poll` | The pause outlasted the cycle's allowance. `deferred` is the number of wallets. |

## If you keep hitting the limit

Pick the fix by cause:

- **Bursts** (429s at the start of a cycle, hourly volume under quota): lower
  `STELLAR_POLL_CONCURRENCY`. Its default of `50` is too high for public
  Horizon; use `10` there and `25` on testnet, then halve it if 429s continue.
- **Hourly volume** (the formula above exceeds your quota): raise
  `STELLAR_POLL_INTERVAL_SECS`, or use a self-hosted or commercial Horizon with
  a higher limit. Lower concurrency spreads out the same requests, so it helps
  here only as far as it makes cycles longer.

See also [Tuning `STELLAR_POLL_CONCURRENCY`](deposit-polling-worker-load-testing.md#tuning-stellar_poll_concurrency).

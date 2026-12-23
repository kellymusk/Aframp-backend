# Benchmark: deposit poll cycle at 500 wallets (#1602)

**Test:** `tests/deposit_polling_worker_load.rs`
- `poll_500_addresses_with_bounded_concurrency` runs in memory and needs no database.
- `poll_once_records_deposits_at_scale` runs the real `poll_once` against Postgres. Its last stage covers 500 wallets.

**Production target:** 500 active wallets polled per cycle at the default
`STELLAR_POLL_CONCURRENCY=50`, with each cycle finishing well inside
`STELLAR_POLL_INTERVAL_SECS` (default 60 s).

## What is measured

A listener stands in for Horizon. It makes one simulated call per wallet,
each taking 20 ms, with at most `concurrency` calls in flight. It uses the
same `buffer_unordered` fan-out as `StellarListener::fetch_deposits_since`.
The database test then runs the real `poll_once`:

1. Pull the pollable wallet list.
2. Fetch deposits.
3. Record a payment and a pending credit for each deposit (`process_deposit`).
4. Advance cursors.

It times two cycles:

| Cycle | What it exercises |
|-------|-------------------|
| First | 500 new deposits: one payment insert and one balance credit per wallet |
| Second | The same 500 deposits again, all taking the tx-hash dedupe path |

Assertions:

- Each of the 500 wallets is credited exactly once, and the second cycle
  adds no duplicates.
- The peak number of simulated Horizon calls in flight never goes above the
  configured concurrency.
- Each cycle finishes in under `POLL_CYCLE_MAX_SECS` (default **30 s**).

## Expected figures (computed from the model)

The Horizon part of a cycle is about `ceil(wallets / concurrency) × latency`:

| Wallets | Concurrency | Latency/call | Horizon phase (bounded) | Sequential equivalent |
|---------|-------------|--------------|-------------------------|-----------------------|
| 500 | 10 | 20 ms | ~1.0 s | 10 s |
| 500 | 25 | 20 ms | ~0.4 s | 10 s |
| 500 | 50 | 20 ms | ~0.2 s | 10 s |
| 500 | 50 | 200 ms (public Horizon) | ~2.0 s | 100 s |

The database phase runs one deposit at a time inside `poll_once`. It grows
linearly with the number of new deposits and usually dominates the first cycle
on a local Postgres. The second cycle is cheaper because every insert hits the
dedupe constraint.

These are model figures, not measurements. Measured times depend on the
database host. To record them, run:

```bash
TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/aframp_test \
  cargo test --test deposit_polling_worker_load -- --nocapture
```

The test prints a `=== 500-wallet poll cycle (#1602) ===` block with the
first-cycle and second-cycle times. Add them to a table here with the hardware
and Postgres version.

## Tuning the threshold

`POLL_CYCLE_MAX_SECS` (test-only, default `30`) is the budget for one cycle.
Keep it below `STELLAR_POLL_INTERVAL_SECS` so a regression that would make the
worker fall behind in production fails CI first. See the
`STELLAR_POLL_CONCURRENCY` tuning notes in `README.md`.

# Enhancement: `GET /metrics` endpoint

**Issue:** [#1584](https://github.com/kellymusk/Aframp-backend/issues/1584)
**Builds on:** [`1250-prometheus-metrics.md`](1250-prometheus-metrics.md)
**Component:** `src/metrics.rs`, `src/lib.rs`, `src/blockchain/worker.rs`,
`src/services/withdrawals.rs`, `src/otp/mod.rs`

## Approach

Instead of adding the `metrics` / `metrics-exporter-prometheus` crates, the
first iteration uses a small dependency-free module (`src/metrics.rs`) of
process-wide atomic counters rendered in the Prometheus text exposition
format. Call sites are one-liners (`crate::metrics::inc_...()`), so swapping
in the crates later only touches `src/metrics.rs`.

## Endpoint

`GET /metrics` returns `text/plain; version=0.0.4`. It holds no per-user data,
but it should still be blocked at the edge / reverse proxy so only the
internal Prometheus scraper can reach it.

## Metrics

| Metric | Type | Where |
|--------|------|-------|
| `aframp_deposit_poll_duration_ms_sum` / `_count` | summary | deposit worker, once per poll cycle (including failed polls) |
| `aframp_deposits_processed_total` | counter | deposit worker, each newly recorded deposit processed successfully |
| `aframp_withdrawal_failures_total` | counter | withdrawals service, when a withdrawal moves to `failed` / `reversed` |
| `aframp_otp_send_failures_total` | counter | `otp::send_code`, when a send fails after retries |
| `aframp_webhook_deliveries_total{outcome="success"\|"failed"}` | counter | `metrics::record_webhook_delivery`, called by the webhook delivery path |

Labels never include user, merchant or wallet ids.

Average poll duration in PromQL:
`rate(aframp_deposit_poll_duration_ms_sum[5m]) / rate(aframp_deposit_poll_duration_ms_count[5m])`.

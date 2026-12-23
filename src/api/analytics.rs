use axum::extract::{Query, State};
use axum::Json;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::extractor::AuthUser;
use crate::error::{bad_request, internal, ApiResult, ErrorCode};
use crate::services::payments::{self, DailyAssetTotal, DailyPaymentAggregate};
use crate::AppState;

/// Widest window one request may cover, in days (inclusive of both ends).
const MAX_WINDOW_DAYS: i64 = 366;
/// Default window when `from` is omitted: today and the 29 days before it.
const DEFAULT_WINDOW_DAYS: i64 = 30;

#[derive(Deserialize)]
pub struct AnalyticsParams {
    pub from: Option<String>,
    pub to: Option<String>,
}

/// Per-asset, per-day summary row derived from the sparse daily aggregates.
#[derive(Serialize)]
pub struct AssetDailySummary {
    pub asset: String,
    pub date: NaiveDate,
    pub total_stroops: i64,
    pub count: i64,
}

#[derive(Serialize)]
pub struct PaymentAnalytics {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub data: Vec<DailyPaymentAggregate>,
    /// Per-asset daily breakdown; empty (never null) when there are no payments.
    pub summary: Vec<AssetDailySummary>,
}

/// One UTC day's confirmed totals inside an [`AssetSummary`].
#[derive(Serialize)]
pub struct SummaryDay {
    pub date: NaiveDate,
    pub total_stroops: i64,
    pub count: i64,
}

/// Confirmed volume for one asset across the whole requested window.
#[derive(Serialize)]
pub struct AssetSummary {
    pub asset: String,
    pub total_stroops: i64,
    pub count: i64,
    /// Days with at least one confirmed payment, oldest first.
    pub days: Vec<SummaryDay>,
}

/// Response of `GET /analytics/payments/summary`.
#[derive(Serialize)]
pub struct PaymentSummary {
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// Number of confirmed payments in the window, across every asset.
    pub count: i64,
    /// Per-asset totals, largest volume first; empty (never null) when there
    /// are no confirmed payments. Volume is only reported per asset because
    /// stroop amounts of different assets are not additive.
    pub assets: Vec<AssetSummary>,
}

/// Builds the per-asset daily summary from the sparse aggregate rows.
fn build_summary(data: &[DailyPaymentAggregate]) -> Vec<AssetDailySummary> {
    data.iter()
        .map(|row| AssetDailySummary {
            asset: row.asset.clone(),
            date: row.date,
            total_stroops: row.total_stroops,
            count: row.count,
        })
        .collect()
}

/// Rolls the sparse per-day rows up into the per-asset summary response.
fn build_payment_summary(
    from: NaiveDate,
    to: NaiveDate,
    data: &[DailyPaymentAggregate],
) -> PaymentSummary {
    let rows: Vec<DailyAssetTotal> = data.iter().map(DailyAssetTotal::from).collect();
    let assets: Vec<AssetSummary> = payments::summarize_daily_totals(rows)
        .into_iter()
        .map(|summary| AssetSummary {
            asset: summary.asset,
            total_stroops: summary.total_stroops,
            count: summary.count,
            days: summary
                .days
                .into_iter()
                .map(|day| SummaryDay {
                    date: day.day,
                    total_stroops: day.total_stroops,
                    count: day.count,
                })
                .collect(),
        })
        .collect();
    PaymentSummary {
        from,
        to,
        count: assets.iter().map(|a| a.count).sum(),
        assets,
    }
}

fn parse_date(name: &str, value: &str) -> ApiResult<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| {
        bad_request(
            ErrorCode::InvalidParameters,
            &format!("{name} must be a YYYY-MM-DD date"),
        )
    })
}

/// A validated, inclusive `[from, to]` window of UTC days and the matching
/// half-open `[start, end)` timestamp range to query.
struct Window {
    from: NaiveDate,
    to: NaiveDate,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

/// Applies the defaults and limits shared by every analytics endpoint.
fn resolve_window(params: &AnalyticsParams) -> ApiResult<Window> {
    let to = match params.to.as_deref() {
        Some(raw) => parse_date("to", raw)?,
        None => Utc::now().date_naive(),
    };
    let from = match params.from.as_deref() {
        Some(raw) => parse_date("from", raw)?,
        None => to - Duration::days(DEFAULT_WINDOW_DAYS - 1),
    };
    if from > to {
        return Err(bad_request(
            ErrorCode::InvalidParameters,
            "from must not be after to",
        ));
    }
    if (to - from).num_days() + 1 > MAX_WINDOW_DAYS {
        return Err(bad_request(
            ErrorCode::InvalidParameters,
            "the date window must not exceed 366 days",
        ));
    }

    let start = from
        .and_hms_opt(0, 0, 0)
        .expect("midnight is valid")
        .and_utc();
    let end = (to + Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .expect("midnight is valid")
        .and_utc();
    Ok(Window {
        from,
        to,
        start,
        end,
    })
}

fn require_merchant(auth: &AuthUser) -> ApiResult<Uuid> {
    auth.merchant_id.ok_or_else(|| {
        bad_request(
            ErrorCode::MerchantNotFound,
            "no merchant associated with this account",
        )
    })
}

/// `GET /analytics/payments` — daily totals of the merchant's confirmed
/// payments per asset, UTC days, sparse (days with no payments are omitted).
pub async fn payments(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<AnalyticsParams>,
) -> ApiResult<Json<PaymentAnalytics>> {
    let merchant_id = require_merchant(&auth)?;
    let window = resolve_window(&params)?;

    let data = payments::daily_confirmed_totals(&state.db, merchant_id, window.start, window.end)
        .await
        .map_err(internal)?;

    let summary = build_summary(&data);

    Ok(Json(PaymentAnalytics {
        from: window.from,
        to: window.to,
        data,
        summary,
    }))
}

/// `GET /analytics/payments/summary` — confirmed payment count for the
/// window plus a per-asset breakdown (total volume, count, and the per-day
/// rows behind them). Same `from`/`to` defaults and limits as
/// [`payments`].
pub async fn payments_summary(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(params): Query<AnalyticsParams>,
) -> ApiResult<Json<PaymentSummary>> {
    let merchant_id = require_merchant(&auth)?;
    let window = resolve_window(&params)?;

    let data = payments::daily_confirmed_totals(&state.db, merchant_id, window.start, window.end)
        .await
        .map_err(internal)?;

    Ok(Json(build_payment_summary(window.from, window.to, &data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agg(asset: &str, date: &str, total_stroops: i64, count: i64) -> DailyPaymentAggregate {
        DailyPaymentAggregate {
            date: date.parse().unwrap(),
            count,
            total_stroops,
            asset: asset.to_string(),
        }
    }

    #[test]
    fn payment_summary_totals_per_asset_and_overall_count() {
        let from: NaiveDate = "2026-06-01".parse().unwrap();
        let to: NaiveDate = "2026-06-03".parse().unwrap();
        let summary = build_payment_summary(
            from,
            to,
            &[
                agg("XLM", "2026-06-01", 15, 2),
                agg("cNGN", "2026-06-01", 100, 1),
                agg("XLM", "2026-06-02", 5, 1),
            ],
        );

        assert_eq!(summary.count, 4);
        assert_eq!(summary.assets.len(), 2);
        assert_eq!(summary.assets[0].asset, "cNGN");
        assert_eq!(summary.assets[1].asset, "XLM");
        assert_eq!(summary.assets[1].total_stroops, 20);
        assert_eq!(summary.assets[1].count, 3);
        assert_eq!(summary.assets[1].days.len(), 2);
    }

    #[test]
    fn payment_summary_of_empty_window_has_empty_assets() {
        let day: NaiveDate = "2026-06-01".parse().unwrap();
        let summary = build_payment_summary(day, day, &[]);
        assert_eq!(summary.count, 0);
        assert!(summary.assets.is_empty());
    }
}

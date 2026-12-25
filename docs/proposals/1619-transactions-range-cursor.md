# Proposal: #1619 — make `from`/`to` on `GET /transactions` work with the cursor

> Status: ready for maintainer apply. `src/` is a protected path on
> `dev-backend` (see CONTRIBUTING.md), so this change ships as a reviewed
> patch rather than a contributor commit under `src/`.
>
> Coverage: `tests/transaction_filters.rs`. The range tests that already work
> are live; `transactions_cursor_paginates_within_a_date_range` is `#[ignore]`d
> until this lands (remove the attribute in the same PR).
> Builds on [1495-transactions-date-range.md](1495-transactions-date-range.md).

## What is already there

`GET /transactions` parses `from`/`to` (a `YYYY-MM-DD` date or an RFC 3339
timestamp), rejects malformed values and `from > to` with `400`, and documents
them in `API.md` and `openapi.yaml`. When either bound is present,
`src/api/transactions.rs` calls `payments::payments_by_merchant_range` and
filters `asset` / `status` in memory.

## What is wrong with that branch

The issue asks that the cursor "still works correctly when a date range is
active". In the range branch it does not:

1. **`cursor` is ignored.** The cursor is decoded only after the range branch
   has already returned, so `?from=…&to=…&cursor=…` returns the same first page
   forever and a client following `next_cursor` loops.
2. **The order flips.** The range query is `ORDER BY created_at ASC`; the
   cursor path is `created_at DESC, id DESC`. The `next_cursor` built by the
   range branch points the wrong way for the list it was taken from.
3. **Unbounded read.** `payments_by_merchant_range` loads every payment in the
   window and truncates with `.take(limit)` afterwards, so a wide range reads
   the whole history for every page.
4. **A date-only `to` means midnight.** `parse_range_bound` turns `2025-03-31`
   into `00:00:00`, so a payment at `2025-03-31T10:00:00Z` is excluded even
   though `API.md` and `openapi.yaml` say `to` covers the whole day. The
   existing `transactions_date_range_filter_returns_only_matching_period` test
   (a payment at `23:59:59`) expects it to be included.

## Change

Do the date filtering in SQL on the keyset path, so there is one query and one
ordering.

### `src/services/payments.rs`

Give `payments_by_merchant_cursor` the two bounds (its only caller is
`transactions::list`):

```rust
pub async fn payments_by_merchant_cursor(
    db: &PgPool,
    merchant_id: Uuid,
    limit: i64,
    cursor: Option<crate::pagination::Cursor>,
    asset: Option<&str>,
    status: Option<&str>,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Vec<Payment>, sqlx::Error> {
    sqlx::query_as::<_, Payment>(&format!(
        "SELECT {PAYMENT_COLUMNS}
           FROM payments
          WHERE merchant_id = $1
            AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3::uuid))
            AND ($4::text IS NULL OR asset = $4)
            AND ($5::text IS NULL OR status = $5)
            AND ($7::timestamptz IS NULL OR created_at >= $7)
            AND ($8::timestamptz IS NULL OR created_at <= $8)
          ORDER BY created_at DESC, id DESC
          LIMIT $6",
    ))
    .bind(merchant_id)
    .bind(cursor.as_ref().map(|c| c.created_at))
    .bind(cursor.as_ref().map(|c| c.id))
    .bind(asset)
    .bind(status)
    .bind(limit + 1)
    .bind(from)
    .bind(to)
    .fetch_all(db)
    .await
}
```

`payments_by_merchant_range` stays as it is: it is the CSV export's row source
and keeps its oldest-first order.

The existing `(merchant_id, created_at DESC, id DESC)` index
(`0028_merchant_cursor_indexes.sql`) serves the range and the order, so no
migration is needed.

### `src/api/transactions.rs`

1. Make a date-only `to` cover the whole day. Add a flag to `parse_range_bound`:

   ```rust
   fn parse_range_bound(raw: &str, field: &str, end_of_day: bool) -> ApiResult<DateTime<Utc>> {
       // …
       if let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
           let naive = if end_of_day {
               date.and_hms_micro_opt(23, 59, 59, 999_999)
           } else {
               date.and_hms_opt(0, 0, 0)
           }
           .ok_or_else(|| bad_request(ErrorCode::InvalidParameters, format!("invalid '{field}' timestamp")))?;
           return Ok(DateTime::from_naive_utc_and_offset(naive, Utc));
       }
       // RFC 3339 branch unchanged: an explicit instant is used as given.
   }
   ```

   and call it with `false` for `from`, `true` for `to`.

2. Delete the whole `if from.is_some() || to.is_some() { … }` branch, and pass
   the bounds to the one remaining query:

   ```rust
   let payments = payments::payments_by_merchant_cursor(
       &state.db, merchant_id, limit, cursor, asset, status, from, to,
   )
   .await
   .map_err(internal)?;
   ```

   The cursor is then decoded, validated and applied the same way with or
   without a range, and `Page::new` / `etag::conditional_json` are unchanged.

## What the tests pin

| Test | Behaviour |
|---|---|
| `transactions_from_only_and_to_only_are_independent_bounds` | one-sided ranges |
| `transactions_range_accepts_rfc3339_bounds_and_is_inclusive_at_both_ends` | instant bounds, inclusive |
| `transactions_range_composes_with_asset_and_status_filters` | AND with the other filters |
| `transactions_empty_range_is_200_with_no_rows` | no match is `200` + empty `data` |
| `transactions_cursor_paginates_within_a_date_range` (ignored) | every in-range row once, newest first, none from outside |

## Open item

`API.md` says a range wider than 366 days is a `400`. Nothing in
`transactions::list` enforces it. Either add the check (`to - from >
Duration::days(366)`) or drop that sentence; it is not part of this issue, so it
is left alone here.

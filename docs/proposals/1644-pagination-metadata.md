# Pagination metadata

All responses built with `pagination::Page` expose `next_cursor`, `has_more`,
and `total_count`. `total_count` is nullable: list endpoints may omit the
count when a matching `COUNT(*)` would be more expensive than the page query.
Endpoints that need dashboard totals should run the count with the identical
filters (in parallel with the data query) and attach it with
`Page::with_total_count`. Cursor pagination remains keyset-based, so inserts
after a request do not change the rows in that response.

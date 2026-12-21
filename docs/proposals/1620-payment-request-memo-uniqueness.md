# Audit: #1620 — memo uniqueness on `payment_requests`

> Status: no `src/` or migration change needed. The guarantee the issue asks for
> is already in the schema; this records the audit and the tests that pin it
> (`tests/payment_request_memo_unique.rs`).

## Findings

The issue worries that two pending payment requests could share a memo on the
same wallet, so a deposit would settle the wrong one. The migration history
rules that out.

| Task in the issue | Finding |
|---|---|
| Audit the migrations for a unique constraint on `(wallet_id, memo)` among non-cancelled requests | `0004_payment_requests.sql` declares `memo TEXT NOT NULL UNIQUE`: **one memo per row in the whole table**, regardless of wallet or status. No later migration drops or relaxes it (`0005`, `0009`, `0013`, `0016`, `0023`, `0028`, `0035` only touch the status check, indexes, `asset` default and `description`). |
| If missing, add a partial unique index `(wallet_id, memo) WHERE status = 'pending'` | Not missing, and the suggested index would be **weaker**: it would let a new request reuse the memo of a paid, expired or cancelled one, so a late deposit carrying the old memo could be attributed to the new request. The existing index `idx_payment_requests_wallet_memo_pending` is a plain (non-unique) partial index that only speeds up the lookup. |
| Make `find_pending_by_wallet_and_memo` handle several matching rows | It already ends in `LIMIT 1`, and with the table-wide `UNIQUE` at most one row can match `pr.memo = $2` anyway. |
| Add a test for concurrent payment requests with the same memo | Added, see below. |

Memo generation (`generate_memo` in `src/services/payment_requests.rs`) draws 14
random bytes (28 hex characters, the Stellar `MEMO_TEXT` limit), and the insert
retries with a fresh memo if Postgres reports a unique violation on the memo
constraint (`is_memo_collision`). A collision is therefore both astronomically
unlikely and handled.

## Tests added

`tests/payment_request_memo_unique.rs`:

| Test | Behaviour |
|---|---|
| `a_second_pending_request_cannot_reuse_a_memo_on_the_same_wallet` | inserting a second `pending` row with an existing memo fails with SQLSTATE `23505` |
| `a_memo_stays_reserved_after_its_request_is_no_longer_pending` | still rejected once the first request is `expired` (what a partial index would have allowed) |
| `two_concurrent_inserts_of_the_same_memo_yield_exactly_one_row` | racing inserts: exactly one wins, the other gets `23505` |
| `concurrent_payment_request_creation_never_shares_a_memo` | 20 concurrent `POST /payment-requests` all succeed with distinct memos, and the stored rows agree |

If a future migration replaces the table-wide constraint with a partial one,
the second and third tests fail, which is the point.

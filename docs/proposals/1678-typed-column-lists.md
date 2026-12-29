# Proposal: typed SQL column lists (#1678)

## Problem

Five constants in `src/services/` are `&str` column lists interpolated into SQL
with `format!()`:

| Constant | File | Decoded into |
|----------|------|--------------|
| `PAYMENT_COLUMNS` | `payments.rs` | `Payment` |
| `WITHDRAWAL_COLUMNS` | `withdrawals.rs` | `Withdrawal` |
| `PR_COLS` | `payment_requests.rs` | `PaymentRequest` |
| `PR_WALLET_COLS` | `payment_requests.rs` | `PaymentRequestWithWallet` |
| `USER_COLS` | `users.rs` (also used by `otp.rs`) | `User` |

Nothing checks them before runtime. A misspelled or renamed column is a Postgres
error; a struct field missing from the list is a sqlx `ColumnNotFound`.

## Options

| | `query_as!` | Typed `Columns` + CI check | `&str` + CI check |
|---|---|---|---|
| Column exists | compile time | CI | CI |
| List covers the struct | compile time | CI | CI |
| Rust and SQL types agree | compile time | no | no |
| Duplicate or malformed names | compile time | compile time | CI |
| Shared column list | no | yes | yes |
| Build needs a database or `.sqlx/` | yes | no | no |
| Call sites to change | all | none | none |

`query_as!` gives the strongest guarantee, but the migration is non-trivial:

- It accepts only string literals, so a shared list cannot be interpolated; each
  query would spell out its columns.
- `status` decodes into an enum, so each query needs an override such as
  `status AS "status: PaymentStatus"`.
- Every build, the Docker image included, needs `DATABASE_URL` or a committed
  `.sqlx/` cache that is regenerated with `cargo sqlx prepare` whenever a query
  or migration changes.

## Recommendation

Adopt typed `Columns` plus the CI check now. Use `query_as!` for new queries that
do not share a column list, once a `.sqlx/` cache exists.

## Already in place

`scripts/check_column_constants.py` compares every constant with a migrated
database and with its struct. It understands both the `&str` and the `Columns`
form, so it can be enabled before or after the refactor. Its tests are in
`scripts/test_check_column_constants.py`.

```bash
DATABASE_URL=postgres://... python3 scripts/check_column_constants.py
```

## Maintainer changes (protected paths)

### 1. Fix what blocks the check

- `src/services/payments.rs` defines `PAYMENT_COLUMNS` twice. One definition lacks
  `confirmed_at`, the other `payment_type`; `Payment` needs both.
- `User` has `accepted_terms_version`, `accepted_terms_at` and
  `accepted_terms_ip`, but `USER_COLS` does not list them and no migration creates
  them. As written, every query that decodes a `User` fails. Either add the
  migration and extend `USER_COLS`, or remove the fields.
- `migrations/0015_push_subscriptions.sql` declares `merchant_id BIGINT`, but
  `merchants.id` is `UUID`, so a fresh database cannot be migrated. It should be
  `UUID`.

### 2. Add `src/services/columns.rs`

```rust
//! Typed SQL column lists.
//!
//! A [`Columns`] is interpolated into SQL through `Display`, exactly like the
//! `&str` constants it replaces: `format!("SELECT {PAYMENT_COLUMNS} FROM ...")`.
//!
//! # Trade-offs
//!
//! * rustc checks the *shape* of the list: empty lists, malformed names and
//!   duplicates fail the build.
//! * rustc does NOT check that a column exists or that the list covers the
//!   `FromRow` struct. `scripts/check_column_constants.py` does, in CI, against
//!   a migrated database.
//! * `sqlx::query_as!` would check names, types and nullability at compile
//!   time, but it accepts only string literals, so each query would repeat its
//!   columns, and every build would need `DATABASE_URL` or a committed `.sqlx/`
//!   cache. See `docs/proposals/1678-typed-column-lists.md`.

use std::fmt;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Columns(&'static [&'static str]);

impl Columns {
    /// Assign the result to a `const` so that a bad list fails the build.
    pub(crate) const fn new(names: &'static [&'static str]) -> Self {
        assert!(!names.is_empty(), "column list is empty");
        let mut i = 0;
        while i < names.len() {
            assert!(is_column_name(names[i]), "malformed column name");
            let mut j = 0;
            while j < i {
                assert!(!same(names[i], names[j]), "duplicate column");
                j += 1;
            }
            i += 1;
        }
        Self(names)
    }
}

impl fmt::Display for Columns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, name) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            f.write_str(name)?;
        }
        Ok(())
    }
}

/// `column` or `alias.column`, in lowercase snake case.
const fn is_column_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let (mut i, mut dots, mut part_len) = (0, 0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'a'..=b'z' | b'_' => part_len += 1,
            b'0'..=b'9' if part_len > 0 => part_len += 1,
            b'.' if part_len > 0 && dots == 0 => {
                dots = 1;
                part_len = 0;
            }
            _ => return false,
        }
        i += 1;
    }
    part_len > 0
}

/// `==` on `str` is not callable in a `const fn`.
const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_as_a_comma_separated_list() {
        const COLS: Columns = Columns::new(&["pr.id", "w.address"]);
        assert_eq!(format!("SELECT {COLS} FROM t"), "SELECT pr.id, w.address FROM t");
    }

    #[test]
    fn recognises_column_names() {
        for good in ["id", "tx_hash", "pr.id", "sha256"] {
            assert!(is_column_name(good), "{good}");
        }
        for bad in ["", "id, name", "Id", "1st", ".id", "pr.", "a.b.c", "id;"] {
            assert!(!is_column_name(bad), "{bad}");
        }
    }
}
```

### 3. Convert the constants

Declare `pub(crate) mod columns;` in `src/services/mod.rs`, then for example:

```rust
const PAYMENT_COLUMNS: Columns = Columns::new(&[
    "id", "merchant_id", "wallet_id", "wallet_address", "tx_hash",
    "amount_stroops", "asset", "network", "status", "confirmations",
    "created_at", "updated_at", "confirmed_at", "flagged", "payment_type",
]);
```

`Columns` implements `Display`, so the `format!("SELECT {PAYMENT_COLUMNS} ...")`
call sites do not change.

### 4. Add `.github/workflows/column-constants.yml`

```yaml
name: Column constants

on:
  push:
    branches: [master, main]
  pull_request:
    branches: [dev-backend]

jobs:
  column-constants:
    name: Column constants match the schema
    runs-on: ubuntu-latest
    services:
      postgres:
        image: postgres:16
        env:
          POSTGRES_PASSWORD: postgres
          POSTGRES_DB: aframp
        ports: ["5432:5432"]
        options: >-
          --health-cmd "pg_isready -U postgres"
          --health-interval 2s
          --health-retries 15
    env:
      DATABASE_URL: postgres://postgres:postgres@localhost:5432/aframp
    steps:
      - uses: actions/checkout@v4
      - name: Test the checker
        run: python3 scripts/test_check_column_constants.py
      - name: Apply migrations
        run: |
          for f in migrations/*.sql; do
            psql "$DATABASE_URL" -X -q -v ON_ERROR_STOP=1 -f "$f"
          done
      - name: Check column constants
        run: python3 scripts/check_column_constants.py
```

It uses `psql`, as in the README, because `sqlx migrate run` tracks migrations by
version number and versions 0015, 0026 and 0040 are each used by more than one
file.

## Limits

The check compares names only, not types or nullability, and covers only the
registered constants, not SQL written inline.

# Fuzz Testing for Aframp

This directory contains fuzz targets for HTTP request body parsing using cargo-fuzz.

## Prerequisites

Install cargo-fuzz:

```bash
cargo install cargo-fuzz
```

## Running Fuzz Tests

Run individual fuzz targets:

```bash
# Fuzz signup endpoint JSON parsing
cargo fuzz run fuzz_signup

# Fuzz login endpoint JSON parsing
cargo fuzz run fuzz_login

# Fuzz payment-request endpoint JSON parsing
cargo fuzz run fuzz_payment_request
```

## Fuzz Targets

### fuzz_signup
Deserializes the real `SignupRequest` and runs the same validators `/signup` does:
- password complexity (`validate_password`): accepted exactly when all four rules hold, one message per failed rule
- email (`is_valid_email`, `normalize_email` idempotence)
- name and phone number (`validate_name`, `normalize_ng_phone_number`)

### fuzz_login
Deserializes the real `LoginRequest` and exercises the code around the database in `/login`:
- pre-DB validation (`is_valid_email`, `normalize_email`, `MAX_PASSWORD_LEN`)
- the IP rate-limit key: derived from the rightmost `X-Forwarded-For` entry (`rightmost_forwarded`, `ip_key`), which a client-supplied prefix must not change
- the account lockout rules (`users::lockout_check`, `users::record_failure`), driven as a series of attempts with a moving clock so locks both hold and expire

### fuzz_payment_request
Tests JSON body parsing for the `/payment-requests` endpoint:
- amount_stroops (i64)
- asset (Optional<String>)
- expires_in_secs (Optional<i64>)

## Corpus

Fuzz corpora are stored in `fuzz/corpus/<target_name>/` and artifacts (crashes) in `fuzz/artifacts/<target_name>/`.

## Lock file check

This directory also contains a regular (non-fuzz) integration test at `fuzz/tests/lockfile.rs` that guards against unapproved dependency changes (see issue #1489).

### What it verifies

- `Cargo.lock` is committed to the repository (it exists and is tracked).
- `Cargo.lock` is up-to-date and satisfies the dependency requirements declared in `Cargo.toml` (i.e. the lock file is consistent with the manifest and has not drifted).

### Why it exists

On the `dev-backend` branch, `Cargo.toml` and `Cargo.lock` are protected paths. A contributor who edits `tests/` and accidentally runs `cargo add` (or otherwise triggers a dependency resolution) will modify `Cargo.lock`, which the Guard CI job flags as a protected-path violation. This test provides an early, local signal that the lock file has changed or drifted, so the problem is caught before CI fails. See `CONTRIBUTING.md` for the policy: do not modify `Cargo.toml` or `Cargo.lock` on `dev-backend`.

### How to run it

This is a regular test, **not** a fuzz target — run it with `cargo test`, not `cargo fuzz`:

```bash
cargo test --manifest-path fuzz/Cargo.toml --test lockfile
```

## Notes

- These fuzz targets focus on JSON deserialization robustness
- They do not test business logic or database interactions
- Run with `--jobs` flag for parallel fuzzing: `cargo fuzz run fuzz_signup -- -jobs=4`
- Set time limits: `cargo fuzz run fuzz_signup -- -max_total_time=300` (5 minutes)
- The lock file check (`fuzz/tests/lockfile.rs`) is a standard integration test, not a fuzz target
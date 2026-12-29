# #1610 — Keep the fuzz targets compiling: `cargo fuzz build` in CI

**Status:** proposal (nothing under `.github/` is changed by this document)

## Problem

`fuzz/fuzz_targets/*.rs` declared their own copies of the request structs and
never called into the `aframp` crate, so they compiled whatever happened to
`validate_password`, `is_valid_email` or the lockout rules, and they fuzzed
nothing past `serde_json`. `fuzz_signup` had already drifted: it deserialized
three fields while the real `SignupRequest` has five.

## What changed

- `fuzz_signup` uses the real `SignupRequest` and the real validators. Password
  complexity is checked as an exact property: accepted if and only if the length,
  uppercase, digit and special-character rules all hold, with one message per
  failed rule.
- `fuzz_login` uses the real `LoginRequest` and covers:
  - **Lockout.** `users::lockout_check` and `users::record_failure` are the
    database-free decisions `users::login` now calls. The target plays the input
    as a series of attempts with a moving clock, so a lock is both held and
    expired.
  - **Rate limit.** The `/login` IP limit is keyed on
    `client_ip::rightmost_forwarded` and `login_rate_limit::ip_key`. The target
    asserts that a client-supplied `X-Forwarded-For` prefix never changes the key.

`login_rate_limit::hit` itself is SQL and is covered by the integration tests,
not by the fuzzers.

## Proposed CI step

Add a job that only builds the targets, so a signature change that breaks them
fails the pull request that makes it. It does not run the fuzzers.

```yaml
# .github/workflows/fuzz-build.yml
name: fuzz-build
on:
  push:
    branches: [dev-backend]
  pull_request:
    branches: [dev-backend]
    paths: ['src/**', 'fuzz/**', 'Cargo.toml', 'Cargo.lock']

jobs:
  fuzz-build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@nightly   # cargo-fuzz needs nightly
      - uses: Swatinem/rust-cache@v2
        with:
          workspaces: |
            . -> target
            fuzz -> target
      - run: cargo install cargo-fuzz --locked
      - run: cargo fuzz build
```

A scheduled job that runs each target for a bounded time
(`cargo fuzz run fuzz_login -- -max_total_time=60`) can follow once the build job
is stable.

## Not verified

`cargo fuzz build` was **not run** for this change: `cargo-fuzz` and a nightly
toolchain are not installed where the change was made, and installing them was
out of scope. Run it once before merging.

## Found while writing `fuzz_login`

`users::login` clears `locked_until` only on a *successful* login. After a lock
expires, a wrong password stores `failed_login_count = 1` but leaves the stale
`locked_until` in place, so the next attempt sees an expired lock, resets the
count to 0 again, and the account never reaches the threshold a second time
until the owner logs in. The fuzz target models the code as it is and does not
assert re-locking. The fix is to set `locked_until = NULL` in the non-locking
`UPDATE`; it is left out here because it changes login behaviour and the issue is
about the fuzz targets.

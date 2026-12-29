# Contributing to Aframp Backend

Thank you for your interest in contributing! This document explains how to contribute safely without touching the existing production backend.

---

## Contributor Sandbox (`dev-backend` branch)

All open-source contributions happen on the **`dev-backend`** branch. A CI guard job (`Guard`) runs on every push and pull request to that branch. **If your changes touch any file outside the sandbox, the CI will fail and your PR cannot be merged.**

The guard is defined in [`.github/workflows/guard.yml`](.github/workflows/guard.yml). Read it if you want to see the exact list of protected paths that are checked.

### What you CAN change on `dev-backend`

| Path | Purpose |
|------|---------|
| `tests/` | New or updated integration and unit tests |
| `docs/` | Documentation, ADRs, proposals |
| `scripts/` | Helper scripts and benchmarks |
| `API.md` | Public API documentation |
| `openapi.yaml` | OpenAPI specification |
| `README.md` | Project README |
| `CHANGELOG.md` | Changelog entries |

### What you CANNOT change on `dev-backend`

Everything else is protected:

- `src/` — production Rust source code
- `migrations/` — database schema migrations
- `Cargo.toml` / `Cargo.lock` — dependency manifest
- `Dockerfile` — container build
- `.github/workflows/` — CI/CD pipelines
- `.github/CODEOWNERS` — code ownership rules
- `SECURITY.md` — security policy

Changes to protected paths require a maintainer-authored PR against the **`main`** branch with an approved code review from `@kelly-musk`.

### Examples of allowed vs. protected changes

| Change | Allowed on `dev-backend`? |
|--------|---------------------------|
| Add `tests/refund_flow.rs` | ✅ Yes |
| Fix a typo in `docs/architecture.md` | ✅ Yes |
| Add a benchmark in `scripts/bench_transfers.sh` | ✅ Yes |
| Document a new endpoint in `openapi.yaml` | ✅ Yes |
| Add an entry to `CHANGELOG.md` | ✅ Yes |
| Fix a bug in `src/handlers/payments.rs` | ❌ No — protected |
| Add a column in `migrations/20250101_add_col.sql` | ❌ No — protected |
| Bump a crate version in `Cargo.toml` | ❌ No — protected |
| Edit `.github/workflows/ci.yml` | ❌ No — protected |

### How to submit a test, a doc improvement, or a proposal

You never need to touch `src/` to contribute:

- **A test** — add or update a file under `tests/`. If you are testing behaviour that does not exist yet, write the test against the expected contract and reference the issue in your PR description; a maintainer will implement the change on `main`.
- **A doc improvement** — edit files under `docs/`, or update `API.md`, `openapi.yaml`, `README.md`, or `CHANGELOG.md`. Proposals and ADRs belong in `docs/`.
- **A proposal** — add a markdown file under `docs/proposals/` (or the relevant `docs/` subdirectory) describing the problem, the proposed design, and the trade-offs. Link it from your PR description and open an issue for discussion.

If your contribution genuinely requires a change in `src/`, open an issue describing the change and let a maintainer handle it in a PR against `main`.

### Do not modify `Cargo.toml` or `Cargo.lock` on `dev-backend`

`Cargo.toml` and `Cargo.lock` are protected paths. On `dev-backend` you must
**not** add, remove, or update dependencies, and you must **not** commit any
change to `Cargo.lock`.

A common accident: running `cargo add <crate>` or `cargo update` while working
in `tests/` rewrites `Cargo.lock` even though you never meant to change
dependencies. If that happens, your PR will fail CI with the **`Cargo.lock up to
date`** check (the `cargo-lock-check` workflow, `.github/workflows/cargo-lock-check.yml`),
and the `Guard` job will flag `Cargo.lock` as a protected-path violation.

**How to recover:**

```bash
# Discard the accidental lock file change
git checkout -- Cargo.lock

# If you already committed it, revert the commit or restore the file:
git checkout HEAD~1 -- Cargo.lock
git commit -m "revert accidental Cargo.lock change"
```

Then push again — the `Cargo.lock up to date` check should pass. If you believe
a dependency change is genuinely required, open an issue and let a maintainer
handle it in a PR against `main`.

---

## Getting Started

1. Fork the repository
2. Clone your fork
3. Checkout `dev-backend`: `git checkout dev-backend`
4. Create a feature branch off `dev-backend`: `git checkout -b my-feature`
5. Make your changes (sandbox paths only)
6. Run tests: `cargo test`
7. Open a PR targeting `dev-backend`

## Running Tests

```bash
# All tests (requires DATABASE_URL)
cargo test

# A specific test file
cargo test --test auth_flow

# With output
cargo test -- --nocapture
```

## Changelog

Every non-trivial PR must update `CHANGELOG.md` in the relevant `[Unreleased]`
section, following the Keep a Changelog categories. Include user-visible
features, API or service behaviour changes, and schema migrations; routine
formatting or typo-only changes do not need an entry.

## Code Style

- Run `cargo fmt` before committing
- Run `cargo clippy` and address all warnings
- Keep test names descriptive: `test_name_describes_what_it_asserts`

### OpenAPI security declarations

Every new endpoint in `openapi.yaml` must declare its auth. Authenticated
endpoints inherit the global `security` (cookieAuth / bearerAuth); admin
endpoints must set `security: [{ adminBearerAuth: [] }]`; public endpoints must
set `security: []` explicitly.

### Middleware scope

Every new route registered in `src/lib.rs` (or `src/main.rs`) must be added to
`tests/middleware_scope.rs` in the same PR. For each route, list it together
with its expected auth scope and assert the matching behaviour:

| Scope | Expected behaviour without credentials |
|-------|----------------------------------------|
| `public` | `200` (or the route's normal success status) |
| `merchant-auth` | `401` |
| `admin-auth` | `401` / `403` |

See `docs/middleware-scope-refactor.md` for the middleware architecture. A route
that lands in the wrong scope is a security bug, and the middleware scope test
is what catches it — do not skip this step when adding routes.

## Examples

The `examples/` directory contains runnable binaries that exercise the backend end-to-end. `cargo test` does **not** compile examples by default, so a broken example can silently slip through the test suite.

**After any change to the service layer (`src/services/`, `src/handlers/`, or `src/routes/`)**, verify that the examples still compile:

```bash
cargo build --examples
```

The CI workflow `.github/workflows/examples-compile.yml` runs this check on every push, but catching the failure locally is faster.

If a service function's signature changes (new required parameter, renamed type, removed field), update any examples that call that function in the same PR. Leave a note in the PR description explaining what changed and why.

---

## Reporting Issues

Use the GitHub issue tracker. See `.github/ISSUE_TEMPLATE/` for templates covering bugs, feature requests, and security vulnerabilities.

**Security issues**: follow the process in `SECURITY.md` — do not open a public issue for a vulnerability.

## Questions

Open a discussion or comment on the relevant issue.
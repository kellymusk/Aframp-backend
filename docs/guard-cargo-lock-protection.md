# Guard workflow: Cargo.lock protection

## Overview

The `Guard` CI job (`.github/workflows/guard.yml`) runs on every push and pull
request to `dev-backend`. It compares the branch against `origin/main` and
fails if any changed file falls outside the contributor sandbox.

`Cargo.lock` is a protected path. It is not listed in `ALLOWED_PREFIXES`, so
any modification to it triggers a guard failure.

## Why Cargo.lock is protected

Contributors work only under `tests/`, `docs/`, `scripts/`, and a handful of
top-level markdown files. Running `cargo add` or `cargo update` while working
in `tests/` silently rewrites `Cargo.lock` even when no dependency change was
intended. Protecting the file ensures the lockfile can only change in a
maintainer PR against `main`, keeping the dependency graph reproducible and
auditable.

The `cargo-lock-check` workflow (`.github/workflows/cargo-lock-check.yml`)
provides a second layer: it runs `cargo check --locked` on every PR to
`dev-backend` and fails if `Cargo.lock` is inconsistent with `Cargo.toml`.

## Test case: Cargo.lock change is rejected

The following scenario shows what happens when a contributor accidentally
modifies `Cargo.lock` on `dev-backend`.

**Setup**

```
git checkout dev-backend
git checkout -b my-feature
cargo add serde_yaml   # accidentally modifies Cargo.lock
git add Cargo.lock
git commit -m "add test helper"
git push origin my-feature
```

**Expected CI result**

The `Guard` job fails with output similar to:

```
🚫 GUARD FAILED — the following files are outside the contributor sandbox:

   ❌  Cargo.lock

On the dev-backend branch, contributors may only edit:
   ✅  tests/        — integration and unit tests
   ✅  docs/         — documentation, ADRs, proposals
   ✅  scripts/      — helper scripts and benchmarks
   ✅  API.md        — public API documentation
   ✅  openapi.yaml  — OpenAPI specification
   ✅  README.md     — project README
   ✅  CHANGELOG.md  — changelog entries

Changes to src/, migrations/, Cargo.toml, Cargo.lock,
Dockerfile, .github/workflows/, and all other paths
require a maintainer PR against the main branch.
```

The `Cargo.lock up to date` job (`cargo-lock-check` workflow) also fails
because `Cargo.lock` now differs from the state on `main`.

**How to recover**

```bash
# Discard the accidental Cargo.lock change before committing:
git checkout -- Cargo.lock

# If already committed:
git checkout HEAD~1 -- Cargo.lock
git commit -m "revert accidental Cargo.lock change"
git push
```

Both CI jobs pass after the revert.

## Protected paths reference

The complete list of protected paths is enforced in `.github/workflows/guard.yml`.
Paths not in `ALLOWED_PREFIXES` are protected. Key examples:

| Path | Protected? |
|------|-----------|
| `tests/` | ✅ Allowed |
| `docs/` | ✅ Allowed |
| `scripts/` | ✅ Allowed |
| `openapi.yaml` | ✅ Allowed |
| `Cargo.lock` | ❌ Protected |
| `Cargo.toml` | ❌ Protected |
| `src/` | ❌ Protected |
| `migrations/` | ❌ Protected |
| `.github/workflows/` | ❌ Protected |

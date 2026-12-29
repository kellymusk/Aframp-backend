# Changelog entry template

`CHANGELOG.md` follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/).
This page is the short version for contributors; `scripts/check_changelog.py`
enforces it.

## Where an entry goes

Add it to `## [Unreleased]` in `CHANGELOG.md`, under **one** of these headings.
Create the heading if it is not there yet; leave out categories you do not use.

| Heading | Use it for |
|---|---|
| `### Added` | New endpoints, fields, query parameters, migrations, features, docs worth knowing about |
| `### Changed` | Behaviour changes to something that already existed, including breaking changes |
| `### Deprecated` | Things that still work but will be removed |
| `### Removed` | Things that no longer exist |
| `### Fixed` | Bug fixes |
| `### Security` | Vulnerabilities, hardening, anything a security review should not have to dig for |

Pick the heading for what the change does to a user of the API or operator of
the service, not for the kind of file you touched.

## How to write it

- One `- ` bullet per change (not `*` or `+`). Wrap long lines and indent the
  continuation by two spaces.
- Say what changed from the outside, in the present tense, then reference the
  issue or PR: `(#1234)`.
- Name endpoints, fields and migration files in backticks.
- Mark breaking changes with **Breaking:** at the start of the bullet, under
  `### Changed` or `### Removed`.
- Use spaces, not tabs.
- Routine formatting or typo-only changes do not need an entry.

## Template

```markdown
## [Unreleased]

### Added
- `GET /example`: what it returns and who it is for (#0000).

### Changed
- **Breaking:** `POST /example` now rejects empty bodies with `400`
  `INVALID_PARAMETERS` instead of creating an empty record (#0000).

### Fixed
- `GET /example` no longer returns duplicate rows when two records share a
  timestamp (#0000).

### Security
- `POST /example` now rate-limits by client IP (#0000).
```

## Releases

Aframp Backend does not publish versioned releases yet. When it does, move the
contents of `[Unreleased]` under a new heading, newest first:

```markdown
## [1.4.0] - 2026-03-02
```

The version is `MAJOR.MINOR.PATCH` and the date is `YYYY-MM-DD`. Each release
uses the same category headings as `[Unreleased]`.

## Older sections

The feature-area sections below `[Unreleased]` in `CHANGELOG.md` (OTP rollout,
per-merchant wallets, payment requests, withdrawals) predate this format. They
are kept as written and the check skips them. New entries do not use that
layout.

## Checking your entry

```bash
python3 scripts/check_changelog.py            # checks CHANGELOG.md
python3 scripts/check_changelog.py path/to/CHANGELOG.md
```

It prints `file:line: problem` for each violation and exits `1` if there is
any. Wiring it into CI means adding a step to a workflow under
`.github/workflows/`, which is outside the contributor sandbox; a maintainer
needs to do that.

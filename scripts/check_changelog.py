#!/usr/bin/env python3
"""
check_changelog.py — validate CHANGELOG.md against the Keep a Changelog format.

Usage:
    python3 scripts/check_changelog.py [path]      # default: CHANGELOG.md

Rules (the contributor-facing version is docs/CHANGELOG_TEMPLATE.md):

  1. The first line is `# Changelog`.
  2. There is at most one `## [Unreleased]` section, and it comes before every
     versioned release.
  3. A versioned release is `## [MAJOR.MINOR.PATCH] - YYYY-MM-DD` with a real
     calendar date, newest first.
  4. Inside `[Unreleased]` and versioned releases, the only `###` headings are
     the six categories (Added, Changed, Deprecated, Removed, Fixed, Security),
     each at most once, each with at least one `- ` entry, and entries sit under
     a category heading.
  5. Entries use `- ` bullets (not `*` or `+`), and lines contain no tabs.

Any other `##` section (feature-area history from before this format was
adopted) is left alone.

Text inside fenced code blocks is ignored.

Exit codes:
    0   The changelog follows the format.
    1   One or more violations (printed as `path:line: message`).
    2   The file could not be read.
"""

import datetime
import re
import sys

CATEGORIES = ("Added", "Changed", "Deprecated", "Removed", "Fixed", "Security")

RELEASE_RE = re.compile(r"^## \[(?P<name>[^\]]+)\](?: - (?P<date>\S+))?\s*$")
SEMVER_RE = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$")
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
FENCE_RE = re.compile(r"^\s*(```|~~~)")


class Section:
    def __init__(self, kind, title, line):
        self.kind = kind  # "unreleased" | "release" | "legacy"
        self.title = title
        self.line = line
        self.categories = {}  # category -> number of entries
        self.current = None  # category currently open
        self.stray_content_line = None  # first line of content before any category


def check(lines):
    errors = []

    def err(line_no, message):
        errors.append((line_no, message))

    def finish(section):
        if section is None:
            return
        if section.kind in ("unreleased", "release"):
            for category, count in section.categories.items():
                if count == 0:
                    err(section.line, f"'### {category}' in {section.title!r} has no '- ' entries")

    if not lines or lines[0].strip() != "# Changelog":
        err(1, "the first line must be '# Changelog'")

    section = None
    sections = []
    unreleased_seen = False
    release_seen = False
    last_date = None
    in_fence = False

    for number, raw in enumerate(lines, 1):
        line = raw.rstrip("\n")

        if FENCE_RE.match(line):
            in_fence = not in_fence
            continue
        if in_fence:
            continue

        if "\t" in line:
            err(number, "tab character; indent with spaces")

        if line.startswith("## "):
            finish(section)
            match = RELEASE_RE.match(line)
            if match is None:
                section = Section("legacy", line, number)
            else:
                name, date = match.group("name"), match.group("date")
                if name == "Unreleased":
                    section = Section("unreleased", line, number)
                    if date:
                        err(number, "[Unreleased] must not carry a date")
                    if unreleased_seen:
                        err(number, "duplicate [Unreleased] section")
                    if release_seen:
                        err(number, "[Unreleased] must come before versioned releases")
                    unreleased_seen = True
                else:
                    section = Section("release", line, number)
                    release_seen = True
                    if not SEMVER_RE.match(name):
                        err(number, f"[{name}] is neither 'Unreleased' nor MAJOR.MINOR.PATCH")
                    if not date:
                        err(number, "a versioned release needs ' - YYYY-MM-DD' after the version")
                    elif not DATE_RE.match(date):
                        err(number, f"release date {date!r} must be YYYY-MM-DD")
                    else:
                        try:
                            parsed = datetime.date.fromisoformat(date)
                        except ValueError:
                            err(number, f"release date {date!r} is not a real calendar date")
                        else:
                            if last_date is not None and parsed > last_date:
                                err(number, "releases must be listed newest first")
                            last_date = parsed
            sections.append(section)
            continue

        if section is None:
            continue

        stripped = line.strip()
        is_blank = stripped == "" or stripped == "---"

        if line.startswith("### "):
            if section.kind == "legacy":
                continue
            title = line[4:].strip()
            if title not in CATEGORIES:
                err(number, f"'### {title}' is not a category ({', '.join(CATEGORIES)})")
                section.current = None
            elif title in section.categories:
                err(number, f"duplicate '### {title}' in {section.title!r}")
                section.current = title
            else:
                section.categories[title] = 0
                section.current = title
            continue

        if section.kind == "legacy":
            continue

        # unreleased / release
        if re.match(r"^[*+] ", line):
            err(number, "use '- ' for entries, not '*' or '+'")
            continue
        if line.startswith("- "):
            if section.current is None:
                err(number, "entry is not under a category heading")
            else:
                section.categories[section.current] += 1
            continue
        if not is_blank and not section.categories and section.stray_content_line is None:
            section.stray_content_line = number
            err(number, f"content before the first category heading of {section.title!r}")

    finish(section)
    return sorted(errors)


def main(argv):
    path = argv[1] if len(argv) > 1 else "CHANGELOG.md"
    try:
        with open(path, encoding="utf-8") as handle:
            lines = handle.readlines()
    except OSError as exc:
        print(f"check_changelog: cannot read {path}: {exc}", file=sys.stderr)
        return 2

    errors = check(lines)
    for line_no, message in errors:
        print(f"{path}:{line_no}: {message}")
    if errors:
        print(f"\n{len(errors)} changelog problem(s). See docs/CHANGELOG_TEMPLATE.md.", file=sys.stderr)
        return 1
    print(f"{path}: OK")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

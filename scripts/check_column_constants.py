#!/usr/bin/env python3
"""
check_column_constants.py — verify the SQL column-list constants in src/ against
a migrated Postgres database and against the Rust structs they are decoded into.

Constants such as PAYMENT_COLUMNS are interpolated into SQL with format!(), so
neither rustc nor sqlx checks them. This script reports:

  * a listed column that does not exist in its table
    (Postgres would raise "column ... does not exist" at runtime);
  * a FromRow struct field that is not in the list
    (sqlx would return ColumnNotFound at runtime);
  * a column listed twice, or a constant defined twice in one file;
  * a *_COLS / *_COLUMNS constant in src/ missing from CONSTANTS below.

A constant may be a `&str` or a `Columns` value (see
docs/proposals/1678-typed-column-lists.md): every string literal in the initialiser
is read as a comma-separated list, so both forms parse the same way.

Usage:
    DATABASE_URL=postgres://... python3 scripts/check_column_constants.py

The database must already have the migrations applied. Requires `psql` on PATH;
no Python packages and no Rust toolchain are needed. The database is only read.

Exit codes:
    0   Every constant matches.
    1   At least one mismatch.
    2   The check could not run (no DATABASE_URL, psql failed, ...).
"""

import os
import re
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

REPO_ROOT = Path(__file__).resolve().parent.parent


class Constant(NamedTuple):
    name: str
    file: str
    # Table alias -> table name; "" is the table of unqualified columns.
    tables: dict[str, str]
    struct: str
    struct_file: str


# Register every new column-list constant here.
CONSTANTS = [
    Constant("PAYMENT_COLUMNS", "src/services/payments.rs", {"": "payments"},
             "Payment", "src/models/payment.rs"),
    Constant("WITHDRAWAL_COLUMNS", "src/services/withdrawals.rs", {"": "withdrawals"},
             "Withdrawal", "src/models/withdrawal.rs"),
    Constant("PR_COLS", "src/services/payment_requests.rs", {"": "payment_requests"},
             "PaymentRequest", "src/models/payment_request.rs"),
    Constant("PR_WALLET_COLS", "src/services/payment_requests.rs",
             {"pr": "payment_requests", "w": "wallets"},
             "PaymentRequestWithWallet", "src/services/payment_requests.rs"),
    Constant("USER_COLS", "src/services/users.rs", {"": "users"},
             "User", "src/models/user.rs"),
]

STRING = r'"(?:[^"\\]|\\.)*"'
CONST_RE = re.compile(
    r"\bconst\s+(\w+_(?:COLS|COLUMNS))\s*:\s*(?:&\s*(?:'static\s+)?str|(?:\w+::)*Columns)\s*="
    rf"((?:{STRING}|[^\";])*);",
    re.S,
)


class CheckError(Exception):
    """The check could not run, as opposed to the check finding a mismatch."""


def strip_comments(source: str) -> str:
    """Drop // comments, leaving string literals intact."""
    return re.sub(rf"({STRING})|//[^\n]*", lambda m: m.group(1) or "", source, flags=re.S)


def find_constants(source: str) -> list[tuple[str, list[str]]]:
    """Every (name, columns) definition in a Rust file, duplicates included."""
    found = []
    for name, initialiser in CONST_RE.findall(strip_comments(source)):
        columns = []
        for literal in re.findall(STRING, initialiser, re.S):
            # A backslash-newline is a Rust line continuation.
            text = re.sub(r"\\\n\s*", "", literal[1:-1])
            columns += [part.strip() for part in text.split(",") if part.strip()]
        found.append((name, columns))
    return found


def struct_columns(source: str, struct: str) -> list[str]:
    """Columns that `#[derive(FromRow)]` requires for `struct`."""
    body = re.search(
        rf"\bstruct\s+{re.escape(struct)}\s*\{{(.*?)^\s*\}}", strip_comments(source), re.S | re.M
    )
    if body is None:
        raise CheckError(f"struct {struct} not found")

    columns, attributes = [], ""
    for line in body.group(1).splitlines():
        line = line.strip()
        if line.startswith("#["):
            attributes += line
            continue
        field = re.match(r"(?:pub(?:\([^)]*\))?\s+)?(?:r#)?(\w+)\s*:", line)
        if field is None:
            continue
        sqlx = " ".join(re.findall(r"#\[sqlx\((.*?)\)\]", attributes))
        attributes = ""
        if re.search(r"\bflatten\b", sqlx):
            raise CheckError(f"{struct}.{field[1]}: #[sqlx(flatten)] is not supported")
        if re.search(r"\b(skip|default)\b", sqlx):
            continue
        rename = re.search(r'\brename\s*=\s*"([^"]+)"', sqlx)
        columns.append(rename[1] if rename else field[1])
    return columns


def check_definition(
    constant: Constant,
    columns: list[str],
    required: list[str],
    schema: dict[str, set[str]],
) -> list[str]:
    """Problems with one definition of a constant."""
    problems = []
    for column in sorted({c for c in columns if columns.count(c) > 1}):
        problems.append(f"lists `{column}` more than once")

    for column in dict.fromkeys(columns):
        alias, _, bare = column.rpartition(".")
        table = constant.tables.get(alias)
        if table is None:
            problems.append(f"`{column}` uses an alias not registered in CONSTANTS")
        elif bare not in schema.get(table, set()):
            problems.append(f"`{column}` does not exist in table `{table}`")

    selected = {c.rpartition(".")[2] for c in columns}
    for column in required:
        if column not in selected:
            problems.append(f"is missing `{column}`, required by struct {constant.struct}")
    return problems


def check(root: Path, constants: list[Constant], schema: dict[str, set[str]]) -> list[str]:
    """Every problem in the tree at `root`."""
    definitions: dict[tuple[str, str], list[list[str]]] = {}
    for path in sorted((root / "src").rglob("*.rs")):
        for name, columns in find_constants(path.read_text(encoding="utf-8")):
            key = (path.relative_to(root).as_posix(), name)
            definitions.setdefault(key, []).append(columns)

    problems = []
    registered = {(c.file, c.name) for c in constants}
    for file, name in definitions:
        if (file, name) not in registered:
            problems.append(f"{file}: {name} is not registered in CONSTANTS in this script")

    for constant in constants:
        where = f"{constant.file}: {constant.name}"
        found = definitions.get((constant.file, constant.name), [])
        if not found:
            problems.append(f"{where} is registered in CONSTANTS but was not found")
            continue
        if len(found) > 1:
            problems.append(f"{where} is defined {len(found)} times")
        struct_source = (root / constant.struct_file).read_text(encoding="utf-8")
        required = struct_columns(struct_source, constant.struct)
        for number, columns in enumerate(found, 1):
            label = f"{where} (definition {number})" if len(found) > 1 else where
            problems += [
                f"{label} {p}" for p in check_definition(constant, columns, required, schema)
            ]
    return problems


def load_schema(database_url: str) -> dict[str, set[str]]:
    """Column names of every table in the database's current schema."""
    query = (
        "SELECT table_name, column_name FROM information_schema.columns"
        " WHERE table_schema = current_schema()"
    )
    command = ["psql", "-X", "-At", "-F", "\t", "-v", "ON_ERROR_STOP=1", "-c", query, database_url]
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=30)
    except FileNotFoundError:
        raise CheckError("psql is not on PATH") from None
    except subprocess.TimeoutExpired:
        raise CheckError("psql timed out after 30s") from None
    if result.returncode != 0:
        raise CheckError(f"psql failed: {result.stderr.strip()}")

    schema: dict[str, set[str]] = {}
    for line in result.stdout.splitlines():
        table, column = line.split("\t")
        schema.setdefault(table, set()).add(column)
    return schema


def main() -> int:
    database_url = os.environ.get("DATABASE_URL")
    try:
        if not database_url:
            raise CheckError("DATABASE_URL is not set")
        schema = load_schema(database_url)
        tables = {table for constant in CONSTANTS for table in constant.tables.values()}
        absent = sorted(tables - schema.keys())
        if absent:
            raise CheckError(f"tables not found: {', '.join(absent)} — are migrations applied?")
        problems = check(REPO_ROOT, CONSTANTS, schema)
    except (CheckError, OSError) as err:
        print(f"ERROR: {err}", file=sys.stderr)
        return 2

    if problems:
        print(f"{len(problems)} column constant problem(s):", file=sys.stderr)
        for problem in problems:
            print(f"  - {problem}", file=sys.stderr)
        return 1
    print(f"OK: {len(CONSTANTS)} column constants match the schema and their structs.")
    return 0


if __name__ == "__main__":
    sys.exit(main())

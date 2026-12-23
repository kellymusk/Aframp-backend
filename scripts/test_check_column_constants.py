#!/usr/bin/env python3
"""Tests for check_column_constants.py. No database needed.

Run: python3 scripts/test_check_column_constants.py
"""

import tempfile
import unittest
from pathlib import Path

import check_column_constants as ccc

STRUCT = """
#[derive(FromRow)]
pub struct Thing {
    /// Not a field: really
    pub id: Uuid,
    #[serde(skip_serializing)]
    pub name: Option<String>,
}
"""
THING = ccc.Constant("THING_COLS", "src/thing.rs", {"": "things"}, "Thing", "src/thing.rs")
SCHEMA = {"things": {"id", "name", "extra"}, "owners": {"id", "email"}}


class ParseTest(unittest.TestCase):
    def test_str_and_columns_forms_parse_alike(self):
        forms = [
            'const THING_COLS: &str = "id, name";',
            'pub(crate) const THING_COLS: &str =\n    "id, \\\n     name";',
            'const THING_COLS: &\'static str = "id,\n      name";',
            'const THING_COLS: Columns = Columns::new(&["id", "name"]);',
            'const THING_COLS: Columns = Columns::new(&[\n  "id", // key; "x"\n  "name",\n]);',
        ]
        for form in forms:
            with self.subTest(form):
                self.assertEqual(ccc.find_constants(form), [("THING_COLS", ["id", "name"])])

    def test_commented_out_constant_is_ignored(self):
        self.assertEqual(ccc.find_constants('// const THING_COLS: &str = "id";'), [])

    def test_struct_fields(self):
        self.assertEqual(ccc.struct_columns(STRUCT, "Thing"), ["id", "name"])

    def test_struct_sqlx_attributes(self):
        source = (
            'struct T {\n  #[sqlx(rename = "kind")]\n  ty: String,\n'
            "  #[sqlx(default)]\n  a: i32,\n  #[sqlx(skip)]\n  b: i32,\n  c: i32,\n}\n"
        )
        self.assertEqual(ccc.struct_columns(source, "T"), ["kind", "c"])

    def test_missing_struct_and_flatten_are_errors(self):
        with self.assertRaises(ccc.CheckError):
            ccc.struct_columns(STRUCT, "Other")
        with self.assertRaises(ccc.CheckError):
            ccc.struct_columns("struct T {\n #[sqlx(flatten)]\n a: A,\n}\n", "T")


class CheckTest(unittest.TestCase):
    def run_check(self, constants_source, constant=THING):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src/thing.rs").write_text(constants_source + STRUCT)
            return ccc.check(root, [constant], SCHEMA)

    def assert_one_problem(self, problems, text):
        self.assertEqual(len(problems), 1, problems)
        self.assertIn(text, problems[0])

    def test_match_with_extra_real_column(self):
        self.assertEqual(self.run_check('const THING_COLS: &str = "id, name, extra";'), [])

    def test_typo(self):
        problems = self.run_check('const THING_COLS: &str = "id, name, extar";')
        self.assert_one_problem(problems, "`extar` does not exist in table `things`")

    def test_struct_field_not_selected(self):
        problems = self.run_check('const THING_COLS: &str = "id";')
        self.assert_one_problem(problems, "missing `name`, required by struct Thing")

    def test_repeated_column(self):
        problems = self.run_check('const THING_COLS: &str = "id, name, id";')
        self.assert_one_problem(problems, "`id` more than once")

    def test_constant_defined_twice(self):
        problems = self.run_check('const THING_COLS: &str = "id, name";\n' * 2)
        self.assert_one_problem(problems, "defined 2 times")

    def test_unregistered_constant(self):
        problems = self.run_check(
            'const THING_COLS: &str = "id, name";\nconst NEW_COLUMNS: &str = "id";'
        )
        self.assert_one_problem(problems, "NEW_COLUMNS is not registered")

    def test_registered_constant_removed(self):
        self.assert_one_problem(self.run_check(""), "was not found")

    def test_aliases_resolve_to_their_own_table(self):
        joined = THING._replace(tables={"t": "things", "o": "owners"})
        ok = 'const THING_COLS: &str = "t.id, t.name, o.email";'
        self.assertEqual(self.run_check(ok, joined), [])
        wrong_table = 'const THING_COLS: &str = "t.id, t.name, o.extra";'
        self.assert_one_problem(self.run_check(wrong_table, joined), "table `owners`")
        unknown = 'const THING_COLS: &str = "t.id, t.name, x.id";'
        self.assert_one_problem(self.run_check(unknown, joined), "alias not registered")


if __name__ == "__main__":
    unittest.main()

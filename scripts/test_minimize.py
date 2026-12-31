"""Offline unit tests for the LeanExport (.ndjson) lead minimizer."""

import json
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import minimize

SCRIPT = Path(minimize.__file__)


def stub_binary(root: Path, body: str) -> Path:
    binary = root / "libafl-llm"
    binary.write_text("#!/usr/bin/env python3\nimport sys\n" + body, encoding="utf-8")
    binary.chmod(binary.stat().st_mode | stat.S_IEXEC)
    return binary


def make_fixture_export() -> bytes:
    """Build a synthetic 5-declaration .ndjson export with shared DAG nodes,
    `let` bindings, unused trailing declarations, and a stubbable proof helper."""
    rows = [
        {
            "meta": {
                "exporter": {"name": "lean4export", "version": "3.2.0"},
                "format": {"version": "3.2.0"},
                "lean": {"githash": "c0ffee", "version": "4.39.0"},
            }
        },
        {"in": 1, "str": {"pre": 0, "str": "Nat"}},
        {"in": 2, "str": {"pre": 1, "str": "zero"}},
        {"in": 3, "str": {"pre": 0, "str": "helperDep"}},
        {"in": 4, "str": {"pre": 0, "str": "helperThm"}},
        {"in": 5, "str": {"pre": 0, "str": "x"}},
        {"in": 6, "str": {"pre": 0, "str": "u"}},
        {"in": 7, "str": {"pre": 0, "str": "target"}},
        {"in": 8, "str": {"pre": 0, "str": "trailing"}},
        {"in": 9, "str": {"pre": 0, "str": "Bad"}},
        {"il": 1, "succ": 0},
        {"il": 2, "param": 6},
        # ie 0: Prop (Sort 0)
        {"ie": 0, "sort": 0},
        # ie 1: Type (Sort 1)
        {"ie": 1, "sort": 1},
        # ie 2: Nat
        {"ie": 2, "const": {"name": 1, "us": []}},
        # ie 3: Nat.zero
        {"ie": 3, "const": {"name": 2, "us": []}},
        # ie 4: helperDep const
        {"ie": 4, "const": {"name": 3, "us": []}},
        # ie 5: helperThm const
        {"ie": 5, "const": {"name": 4, "us": []}},
        # ie 6: Bad const (triggers divergence!)
        {"ie": 6, "const": {"name": 9, "us": []}},
        # ie 7: curried binary op: ((helperThm Bad) Nat.zero) -> first arg `Bad` must be reachable!
        {"ie": 7, "app": {"fn": 5, "arg": 6}},
        {"ie": 9, "app": {"fn": 7, "arg": 3}},
        # ie 8: let x : Nat := Nat.zero; ((helperThm Bad) Nat.zero)  [note: #0 unused in body!]
        {
            "ie": 8,
            "letE": {"name": 5, "type": 2, "value": 3, "body": 9, "nondep": False},
        },
        # Decl 0: inductive Nat : Type := [Nat.zero : Nat]
        {
            "inductive": {
                "types": [
                    {
                        "all": [1],
                        "ctors": [2],
                        "hasEta": False,
                        "hasLargeElim": True,
                        "hasProjections": False,
                        "isImpredicative": False,
                        "isK": False,
                        "isRec": False,
                        "isUnsafe": False,
                        "levelParams": [],
                        "name": 1,
                        "numIndices": 0,
                        "numNested": 0,
                        "numParams": 0,
                        "type": 1,
                    }
                ],
                "ctors": [
                    {
                        "cidx": 0,
                        "induct": 1,
                        "isUnsafe": False,
                        "levelParams": [],
                        "name": 2,
                        "numFields": 0,
                        "numParams": 0,
                        "type": 2,
                    }
                ],
                "recs": [],
            }
        },
        # Decl 1: def helperDep : Nat := Nat.zero (only used in helperThm's proof value!)
        {
            "def": {
                "all": [3],
                "hints": "regular",
                "levelParams": [],
                "name": 3,
                "safety": "safe",
                "type": 2,
                "value": 3,
            }
        },
        # Decl 2: thm helperThm : Prop := helperDep (can be stubbed to axiom if still needed, or dropped!)
        {
            "thm": {
                "all": [4],
                "levelParams": [],
                "name": 4,
                "type": 0,
                "value": 4,
            }
        },
        # Decl 3: axiom Bad : Prop
        {
            "axiom": {
                "isUnsafe": False,
                "levelParams": [],
                "name": 9,
                "type": 0,
            }
        },
        # Decl 4: def target.{u} : Prop := let x : Nat := Nat.zero; (helperThm Bad)
        # Note `u` (name 6) is an unused universe parameter!
        {
            "def": {
                "all": [7],
                "hints": "regular",
                "levelParams": [6],
                "name": 7,
                "safety": "safe",
                "type": 0,
                "value": 8,
            }
        },
        # Decl 5: trailing declaration after target
        {
            "def": {
                "all": [8],
                "hints": "regular",
                "levelParams": [],
                "name": 8,
                "safety": "safe",
                "type": 2,
                "value": 3,
            }
        },
    ]
    return "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode(
        "utf-8"
    )


class MinimizeUnitTests(unittest.TestCase):
    def test_lower_bvars_respects_bound_variable_capture(self) -> None:
        raw = make_fixture_export()
        exp = minimize.Export.parse(raw)
        # bvar 0 at cutoff 0 cannot be lowered (returns None)
        b0 = exp.new_expr({"bvar": 0})
        self.assertIsNone(exp.lower_bvars(b0, 0))
        # bvar 1 at cutoff 0 lowers to bvar 0
        b1 = exp.new_expr({"bvar": 1})
        lowered = exp.lower_bvars(b1, 0)
        self.assertIsNotNone(lowered)
        assert lowered is not None
        self.assertEqual(exp.exprs[lowered]["bvar"], 0)
        # Inside a binder (`lam`), bvar 0 refers to the inner `lam` (depth 1), so it is preserved!
        lam_using_inner = exp.new_expr(
            {"lam": {"binderInfo": "default", "name": 5, "type": 0, "body": b0}}
        )
        lowered_lam = exp.lower_bvars(lam_using_inner, 0)
        self.assertEqual(lowered_lam, lam_using_inner)

    def test_minimizes_prefix_let_wrapper_unused_level_and_dead_deps(self) -> None:
        raw = make_fixture_export()

        # Predicate: export contains a `def` named `target` whose value references `Bad`.
        def pred(candidate: bytes) -> bool:
            exp = minimize.Export.parse(candidate)
            for decl in exp.decls:
                if "def" in decl and exp.name_str(decl["def"]["name"]) == "target":
                    used = {exp.name_str(n) for n in exp.decl_used_const_names(decl)}
                    has_bad_decl = any(
                        "axiom" in d and exp.name_str(d["axiom"]["name"]) == "Bad"
                        for d in exp.decls
                    )
                    return "Bad" in used and has_bad_decl
            return False

        minimized, final_bytes, evals = minimize.minimize_export(raw, pred)
        self.assertGreater(evals, 0)
        self.assertLess(len(final_bytes), len(raw))
        # Should drop `trailing`, `Nat`, `helperDep`, `helperThm`, unwrap `let` and `app`,
        # and prune the unused universe parameter `u`!
        self.assertEqual(
            minimized.pretty_decls(),
            [
                "axiom Bad : Prop",
                "def target : Prop := Bad",
            ],
        )
        self.assertEqual(minimized.decls[-1]["def"]["levelParams"], [])

    def test_stubs_preceding_theorem_to_axiom_to_drop_its_proof_dependencies(
        self,
    ) -> None:
        raw = make_fixture_export()

        # Predicate requires BOTH `helperThm` and `Bad` to stay applied in `target`,
        # and every referenced constant to remain declared.
        def pred(candidate: bytes) -> bool:
            exp = minimize.Export.parse(candidate)
            declared: set[str] = set()
            for decl in exp.decls:
                for n in exp.decl_defined_names(decl):
                    declared.add(exp.name_str(n))
                for n in exp.decl_used_const_names(decl):
                    if exp.name_str(n) not in declared:
                        return False
            for decl in exp.decls:
                if "def" in decl and exp.name_str(decl["def"]["name"]) == "target":
                    used = {exp.name_str(n) for n in exp.decl_used_const_names(decl)}
                    return {"helperThm", "Bad"} <= used
            return False

        minimized, _, _ = minimize.minimize_export(raw, pred, allow_axioms=True)
        # `helperThm` becomes an `axiom`, which severs `helperDep` and `Nat`!
        self.assertEqual(
            minimized.pretty_decls(),
            [
                "axiom helperThm : Prop",
                "axiom Bad : Prop",
                "def target : Prop := (helperThm Bad)",
            ],
        )

    def test_cli_end_to_end_with_check_exports_and_contains_filter(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = stub_binary(
                root,
                """
import json
from pathlib import Path

assert sys.argv[1:] == ["check-exports", "--checkers", "official,sokonanoda"]
Path(__file__).with_suffix(".started").touch(exist_ok=False)
for path in sys.stdin:
    text = Path(path.rstrip()).read_text()
    bad = '"Bad"' in text
    location = "positivity.rs:200" if '"target"' in text else "other.rs:1"
    results = {
        "official": {
            "verdict": "rejected" if bad else "accepted",
            "seconds": 0.01,
            "output": "",
        },
        "sokonanoda": {
            "verdict": "panic" if bad else "accepted",
            "seconds": 0.02,
            "output": location if bad else "",
        },
    }
    print(json.dumps(results), flush=True)
""",
            )

            inp = root / "lead.ndjson"
            out = root / "min.ndjson"
            inp.write_bytes(make_fixture_export())

            done = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    str(inp),
                    "--output",
                    str(out),
                    "--binary",
                    str(binary),
                    "--expect",
                    "official=rejected",
                    "--expect",
                    "sokonanoda=panic",
                    "--contains",
                    "sokonanoda=positivity.rs:200",
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            report = json.loads(done.stdout)
            self.assertTrue(out.is_file())
            self.assertLess(report["bytes_after"], report["bytes_before"])
            self.assertEqual(report["declarations_after"], 2)
            # `--contains sokonanoda=positivity.rs:200` kept `target` instead of slipping into `other.rs:1`!
            self.assertTrue(any("def target" in line for line in report["witness"]))

    def test_initial_failure_reports_all_requested_verdicts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = stub_binary(
                root,
                """
assert sys.argv[1:] == ["check-exports", "--checkers", "a,b", "--timeout-ms", "17"]
reply = '{"a":{"verdict":"yes","output":""},"b":{"verdict":"no","output":""}}'
for path in sys.stdin:
    print(reply, flush=True)
""",
            )
            inp = root / "lead.ndjson"
            inp.write_bytes(make_fixture_export())
            done = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT),
                    str(inp),
                    "--output",
                    str(root / "min.ndjson"),
                    "--binary",
                    str(binary),
                    "--timeout-ms",
                    "17",
                    "--expect",
                    "a=yes",
                    "--contains",
                    "b=missing",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(done.returncode, 2)
            self.assertIn("observed verdicts: {'a': 'yes', 'b': 'no'}", done.stderr)
            self.assertFalse((root / "min.ndjson").exists())

    def test_expectation_needs_consistent_verdicts_and_every_snippet(self) -> None:
        with self.assertRaisesRegex(ValueError, "at least one --expect"):
            minimize.expectation([], [("a", "x")])
        with self.assertRaisesRegex(ValueError, "conflicting --expect verdicts"):
            minimize.expectation([("a", "rejected"), ("a", "accepted")], [])
        holds = minimize.expectation(
            [("a", "rejected"), ("a", "rejected")], [("b", "positivity.rs")]
        )
        self.assertTrue(
            holds({"a": ("rejected", ""), "b": ("panic", "at positivity.rs:200")})
        )
        self.assertFalse(holds({"a": ("rejected", ""), "b": ("panic", "other.rs")}))
        self.assertFalse(
            holds({"a": ("accepted", ""), "b": ("panic", "positivity.rs")})
        )

    def test_check_exports_errors_include_stderr(self) -> None:
        for reply, message in [
            ("sys.exit(2)", "exited"),
            ("print('bad reply', flush=True)", "invalid JSON"),
            ("print('{}', flush=True)", "invalid checker result"),
        ]:
            with self.subTest(reply=reply), tempfile.TemporaryDirectory() as tmp:
                binary = stub_binary(
                    Path(tmp),
                    "print('diagnostic', file=sys.stderr, flush=True)\n" + reply,
                )
                with (
                    self.assertRaisesRegex(
                        ValueError, f"check-exports .*{message}.*diagnostic"
                    ),
                    minimize.check_exports(binary, ["a"], None) as judge,
                ):
                    judge(make_fixture_export())

    def test_broken_pipe_preserves_check_exports_diagnostic(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            binary = stub_binary(
                Path(tmp),
                """
import os
sys.stdin.readline()
os.close(0)
print("stopping early", file=sys.stderr, flush=True)
print('{"a":{"verdict":"yes","output":""}}', flush=True)
""",
            )
            with (
                self.assertRaisesRegex(
                    ValueError, "check-exports exited.*stopping early"
                ),
                minimize.check_exports(binary, ["a"], None) as judge,
            ):
                self.assertEqual(judge(b"first"), {"a": ("yes", "")})
                judge(b"second")

    def test_shrinks_nested_subterm_in_place_under_used_let_binder(self) -> None:
        exp = minimize.Export.parse(make_fixture_export())
        # Build `let x : Nat := Nat.zero; ((helperThm (Bad #0)) Nat.zero)` so `#0` is genuinely used!
        b0 = exp.new_expr({"bvar": 0})
        bad_b0 = exp.new_expr({"app": {"fn": 6, "arg": b0}})
        wrapped = exp.new_expr(
            {"app": {"fn": exp.new_expr({"app": {"fn": 5, "arg": bad_b0}}), "arg": 3}}
        )
        let_used = exp.new_expr(
            {
                "letE": {
                    "name": 5,
                    "type": 2,
                    "value": 3,
                    "body": wrapped,
                    "nondep": True,
                }
            }
        )
        exp.decls[4]["def"]["value"] = let_used
        raw = exp.serialize()

        # Require `target` to retain a `letE` whose body applies `Bad` to `#0`.
        def pred(candidate: bytes) -> bool:
            cand = minimize.Export.parse(candidate)
            pretty = cand.pretty_decls()
            for idx, decl in enumerate(cand.decls):
                if "def" in decl and cand.name_str(decl["def"]["name"]) == "target":
                    return "let " in pretty[idx] and "(Bad #0)" in pretty[idx]
            return False

        minimized, _, _ = minimize.minimize_export(raw, pred)
        # Curried outer `(helperThm (Bad #0) Nat.zero)` shrinks in place inside `let` to `(Bad #0)`!
        self.assertIn(
            "def target : Prop := (let x : Prop := Prop; (Bad #0))",
            minimized.pretty_decls(),
        )


if __name__ == "__main__":
    unittest.main()

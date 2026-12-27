"""Offline checks for the comparison of two arms."""

import json
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Sequence
from pathlib import Path

import compare

SCRIPT = Path(compare.__file__)


def bitmap(regions: set[int]) -> str:
    """The recorded form of `regions`, all below 16."""
    return sum(1 << r for r in regions).to_bytes(2, "little").hex()


def coverage(regions: set[int]) -> dict:
    return {"regions": bitmap(regions), "complete": True}


def attempt(
    regions: set[int] | None, verdict="rejected", depth=0, tokens=(10, 5)
) -> dict:
    """A request whose mutant reaches `regions`, or whose reply is invalid."""
    site = {"depth": depth}
    row = {"parent": "p", "site": site, "seed": 7, "intent": "same", "tokens": tokens}
    row |= {"admitted": False}
    if regions is None:
        return row | {"disposition": "invalid", "error": "expected one Lean term"}
    checked = {"official": {"verdict": verdict}, "coverage": coverage(regions)}
    mutant = str(sorted(regions))
    return row | {"disposition": "checked", "mutant": mutant, "checked": checked}


class CompareTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.settings = {"schema_version": 7, "sampling": {"num_predict": 100}}

    def write(
        self, name: str, attempts: list[dict], floor: Sequence[dict] | None = ()
    ) -> Path:
        """A run whose only parent reaches region 0, with `self.settings`."""
        run = self.root / name
        run.mkdir()
        parent = {
            "sha256": "p",
            "admitted": True,
            "checked": {"coverage": coverage({0})},
        }
        for file, content in {
            "summary.json": {},
            "calibration.json": {"seeds": [parent, {"admitted": False}]},
            "run.json": self.settings | dict(zip(("arm", "seed"), name.split("-"))),
        }.items():
            (run / file).write_text(json.dumps(content))
        if floor is not None:
            (run / "floor.json").write_text(json.dumps(list(floor)))
        lines = "".join(json.dumps(a) + "\n" for a in attempts)
        (run / "attempts.jsonl").write_text(lines)
        return run

    def report(self) -> dict:
        command = [sys.executable, SCRIPT, self.root, "--seeds=1", "--k=2", "--swaps=9"]
        done = subprocess.run(command, check=False, capture_output=True, text=True)
        if done.returncode:
            raise SystemExit(done.stderr)
        return json.loads(done.stdout)

    def test_a_rejection_is_what_the_mutant_reaches_beyond_its_parent(self) -> None:
        attempts = [
            attempt({0, 1, 8}),
            attempt({0, 1}, "accepted"),
            attempt(None),
            attempt({0, 2}, "timeout"),
        ]
        run = self.write("minimal-1", attempts)
        self.assertEqual(
            compare.Run.load(run, 2).results,
            [
                compare.Result(20, True, rejection=frozenset({1, 8})),
                compare.Result(20, True, accepted="[0, 1]"),
                compare.Result(20),
                compare.Result(20, True),
            ],
        )

    def test_a_repeated_mutant_counts_as_its_first_check(self) -> None:
        again = attempt(None) | {"disposition": "duplicate"}
        attempts = [
            attempt({0, 1}),
            again | {"mutant": "[0, 1]", "tokens": (30, 5)},
            again | {"mutant": "a seed"},
        ]
        self.assertEqual(
            compare.Run.load(self.write("minimal-1", attempts), 2).results,
            [
                compare.Result(20, True, rejection=frozenset({1})),
                compare.Result(40, True, rejection=frozenset({1})),
                compare.Result(20, True),
            ],
        )

    def test_a_repeat_from_another_parent_takes_its_way_from_there(self) -> None:
        joined = attempt({0, 1}, "accepted") | {"admitted": True}
        again = attempt(None) | {"disposition": "duplicate", "mutant": "[0, 1, 5]"}
        attempts = [joined, attempt({0, 1, 5}), again | {"parent": "[0, 1]"}]
        run = compare.Run.load(self.write("typed-1", attempts), 2)
        self.assertEqual([r.rejection for r in run.results[1:]], [{1, 5}, {5}])

    def test_a_request_without_tokens_costs_the_longest_reply(self) -> None:
        run = self.write("minimal-1", [attempt(None), attempt(None, tokens=None)])
        self.assertEqual([r.cost for r in compare.Run.load(run, 2).results], [20, 210])

    def test_arms_count_up_to_the_cost_of_the_cheaper_one(self) -> None:
        self.write("minimal-1", [attempt({1}), attempt({2, 8}, depth=1)])
        costly = [attempt({1}, tokens=(30, 5)), attempt({2, 9}, "rejected", 1, (30, 5))]
        self.write("typed-1", costly)
        report = self.report()
        self.assertEqual(report["floor"], 0)
        self.assertEqual(report["same"], report["all intents"])
        everywhere = report["same"]["all sites"]
        self.assertEqual(everywhere["visits"], 2)
        # The first arm spends 40, which covers only one of the second's requests.
        for name, minimal, typed in (
            ("replies that elaborate", 2, 1),
            ("accepted mutants", 0, 0),
            ("distinct rejections", 2, 1),
            ("distinct rejections above the floor", 2, 1),
        ):
            counts = everywhere[name]
            self.assertEqual((counts["minimal"], counts["typed"]), (minimal, typed))
        self.assertEqual(report["same"]["a binder in scope"]["visits"], 1)

    def test_a_rejection_that_a_constant_gives_is_on_the_floor(self) -> None:
        attempts = [attempt({0, 1}), attempt({0, 2}), attempt({3}, "accepted")]
        # A constant that is accepted, or makes no mutant, takes nothing away.
        floor = [attempt({0, 1}), attempt({0, 2}, "accepted"), attempt(None)]
        self.write("minimal-1", attempts, floor)
        self.write("typed-1", attempts)
        report = self.report()
        self.assertEqual(report["floor"], 1)
        everywhere = report["same"]["all sites"]
        for name, count in (
            ("accepted mutants", 1),
            ("distinct rejections", 2),
            ("distinct rejections above the floor", 1),
        ):
            counts = everywhere[name]
            self.assertEqual((counts["minimal"], counts["typed"]), (count, count))

    def test_runs_without_a_floor_keep_the_other_measures(self) -> None:
        self.settings.update(schema_version=9, floor=False)
        for arm in ("minimal", "typed"):
            self.write(f"{arm}-1", [attempt({1})], floor=None)
        report = self.report()
        self.assertIsNone(report["floor"])
        everywhere = report["same"]["all sites"]
        self.assertNotIn("distinct rejections above the floor", everywhere)
        for name, count in (
            ("replies that elaborate", 1),
            ("accepted mutants", 0),
            ("distinct rejections", 1),
        ):
            self.assertEqual(
                everywhere[name], {"minimal": count, "typed": count, "p": 1}
            )

    def test_schema_9_reads_a_measured_floor(self) -> None:
        self.settings.update(schema_version=9, floor=True)
        run = self.write("minimal-1", [attempt({1})], [attempt({0, 1})])
        self.assertEqual(compare.Run.load(run, 2).floor, {frozenset({1})})

    def test_only_a_consistent_difference_gets_a_small_p(self) -> None:
        good, bad = compare.Result(1, True), compare.Result(1)
        arms = ["minimal", "typed"]

        def p(visits: Sequence[compare.Visit]) -> float:
            compared = compare.compare(visits, arms, set(), 200)
            return compared["replies that elaborate"]["p"]

        seeds = [str(i) for i in range(20)]
        self.assertLess(p([(seed, bad, good) for seed in seeds]), 0.02)
        halves = [(bad, good), (good, bad)] * 10
        balanced = [(seed, *pair) for seed, pair in zip(seeds, halves, strict=True)]
        self.assertEqual(p(balanced), 1)
        # Twenty visits to one seed are one observation, not twenty.
        self.assertEqual(p([("one", bad, good)] * 20), 1)

    def test_an_admitted_mutant_is_a_parent_in_its_seeds_lineage(self) -> None:
        joined = attempt({0, 1}, "accepted") | {"admitted": True}
        child = attempt({0, 1, 5}) | {"parent": "[0, 1]"}
        run = compare.Run.load(self.write("typed-1", [joined, child]), 2)
        self.assertEqual(run.visits, [("p", 7, "same")] * 2)
        self.assertEqual(run.results[1].rejection, {5})

    def test_a_child_and_the_floor_start_from_the_whole_parent(self) -> None:
        self.settings["schema_version"] = 8
        joined = attempt({0, 1}, "accepted") | {
            "admitted": True,
            "whole": {"coverage": coverage({0, 1, 2})},
        }
        child = attempt({0, 2, 5}) | {"parent": joined["mutant"]}
        constant = attempt({0, 2, 6}) | {"parent": joined["mutant"]}
        run = compare.Run.load(self.write("typed-1", [joined, child], [constant]), 2)
        self.assertEqual(run.results[1].rejection, {5})
        self.assertEqual(run.floor, {frozenset({6})})

    def test_arms_pair_by_lineage_when_their_corpora_grow_apart(self) -> None:
        self.write("minimal-1", [attempt({0, 2}), attempt({0, 3})])
        joined = attempt({0, 1}, "accepted") | {"admitted": True}
        child = attempt({0, 1, 4}, depth=1) | {"parent": "[0, 1]"}
        self.write("typed-1", [joined, child])
        report = self.report()["same"]
        counts = report["all sites"]["distinct rejections"]
        self.assertEqual((counts["minimal"], counts["typed"]), (2, 1))
        # Only typed's second request edits a site with a binder in scope.
        self.assertEqual(report["a binder in scope"]["visits"], 1)
        self.assertEqual(report["no binder in scope"]["visits"], 2)

    def test_runs_that_are_not_paired_are_refused(self) -> None:
        self.write("minimal-1", [attempt({1})])
        self.write("typed-1", [attempt({1}) | {"seed": 8}])
        with self.assertRaisesRegex(SystemExit, "visits of seed 1 differ"):
            self.report()

    def test_runs_that_differ_in_more_than_arm_and_seed_are_refused(self) -> None:
        self.write("minimal-1", [attempt({1})])
        self.settings["grow"] = False
        self.write("typed-1", [attempt({1})])
        with self.assertRaisesRegex(SystemExit, "runs differ in grow"):
            self.report()

    def test_a_run_with_the_old_floor_is_refused(self) -> None:
        run = self.write("minimal-1", [attempt({1})])
        (run / "run.json").write_text(json.dumps({"schema_version": 6}))
        with self.assertRaisesRegex(SystemExit, "schema version 6"):
            compare.Run.load(run, 2)

    def test_only_complete_profiles_have_regions(self) -> None:
        self.assertEqual(compare.regions(coverage({3, 9})), {3, 9})
        self.assertEqual(compare.regions(coverage({3}) | {"complete": False}), set())
        self.assertEqual(compare.regions(None), set())


if __name__ == "__main__":
    unittest.main()

"""Offline checks for the comparison of two arms."""

import json
import tempfile
import unittest
from pathlib import Path

import compare


def bitmap(regions: set[int]) -> str:
    """The recorded form of `regions`, all below 16."""
    return sum(1 << r for r in regions).to_bytes(2, "little").hex()


def attempt(verdict: str | None, regions: set[int], tokens: list[int] | None) -> dict:
    row = {"parent": "p", "site": {}, "seed": 7, "intent": "same", "tokens": tokens}
    if verdict is None:
        return row | {"disposition": "invalid", "error": "expected one Lean term"}
    coverage = {"regions": bitmap(regions), "complete": True}
    checked = {"official": {"verdict": verdict}, "coverage": coverage}
    mutant = f"{verdict} {sorted(regions)}"
    return row | {"disposition": "checked", "mutant": mutant, "checked": checked}


class CompareTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def write(self, name: str, attempts: list[dict], floor: list[int]) -> None:
        """A run whose seed reaches region 0."""
        run = self.root / name
        run.mkdir()
        coverage = {"regions": bitmap({0}), "complete": True}
        seed = {"admitted": True, "checked": {"coverage": coverage}}
        skipped = {"admitted": False, "checked": None}
        for file, content in {
            "summary.json": {},
            "calibration.json": {"seeds": [seed, skipped]},
            "floor.json": {"regions": floor},
            "regions.json": [["a.cpp", "f", [1, 1, 1, 9]]],
            "run.json": {"sampling": {"num_predict": 100}},
        }.items():
            (run / file).write_text(json.dumps(content))
        lines = "".join(json.dumps(a) + "\n" for a in attempts)
        (run / "attempts.jsonl").write_text(lines)

    def compare(self, seeds: int = 1, budget: float = 60, wins: int = 1) -> dict:
        arms = ["minimal", "typed"]
        return compare.compare(self.root, arms, seeds, budget, 2, wins)

    def test_only_accepted_mutants_beyond_the_seeds_and_the_floor_count(self) -> None:
        cost_20 = [10, 5]
        self.write(
            "minimal-1",
            [
                attempt("accepted", {0, 1, 2, 9}, cost_20),
                attempt("rejected", {3}, cost_20),
                attempt("accepted", {0, 2}, cost_20),
                attempt("accepted", {4}, cost_20),
            ],
            floor=[1],
        )
        unread = attempt(None, set(), cost_20)
        self.write("typed-1", [unread] * 4, floor=[1])
        report = self.compare()
        minimal = report["arms"]["minimal"]
        self.assertEqual(minimal["requests"], [3])
        self.assertEqual(minimal["new"], [3])
        self.assertEqual(minimal["beyond_floor"], [2])
        self.assertEqual(minimal["without_largest_reply"], [1])
        self.assertEqual(minimal["union"]["accepted_mutants"], 2)
        self.assertEqual(minimal["outcomes"], {"accepted": 2, "rejected": 1})
        self.assertEqual(report["arms"]["typed"]["outcomes"], {"invalid": 3})
        self.assertEqual(report["leader"], "minimal")

    def test_a_request_without_tokens_costs_the_longest_reply(self) -> None:
        attempts = [attempt("accepted", {1}, t) for t in ([10, 5], None, [10, 5])]
        for arm in ("minimal", "typed"):
            self.write(f"{arm}-1", attempts, floor=[])
        for budget, requests in ((229, 1), (230, 2)):
            typed = self.compare(budget=budget)["arms"]["typed"]
            self.assertEqual(typed["requests"], [requests])
        with self.assertRaisesRegex(SystemExit, "less than the budget"):
            self.compare(budget=1000)

    def test_a_leader_needs_enough_seeds_and_the_larger_union(self) -> None:
        reached = {
            "minimal": [{1, 2, 3, 4}, set(), set()],
            "typed": [set(), {5}, {5}],
        }
        for arm, seeds in reached.items():
            for seed, regions in enumerate(seeds, start=1):
                attempts = [attempt("accepted", regions, [60, 1])]
                self.write(f"{arm}-{seed}", attempts, floor=[])
        report = self.compare(seeds=3, budget=62, wins=2)
        self.assertEqual(report["seeds_won"], {"minimal": 1, "typed": 2})
        self.assertIsNone(report["leader"])

    def test_runs_that_are_not_paired_are_refused(self) -> None:
        self.write("minimal-1", [attempt("accepted", {1}, [70, 1])], floor=[])
        other = attempt("accepted", {1}, [70, 1]) | {"seed": 8}
        self.write("typed-1", [other], floor=[])
        with self.assertRaisesRegex(SystemExit, "visits of seed 1 differ"):
            self.compare()

    def test_older_runs_list_their_regions(self) -> None:
        self.assertEqual(compare.regions({"regions": [3, 9], "complete": True}), {3, 9})
        coverage = {"regions": bitmap({3, 9}), "complete": True}
        self.assertEqual(compare.regions(coverage), {3, 9})
        self.assertEqual(compare.regions(coverage | {"complete": False}), set())
        self.assertEqual(compare.regions(None), set())


if __name__ == "__main__":
    unittest.main()

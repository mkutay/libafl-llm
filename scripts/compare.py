"""Compare two arms at the same inference cost, over paired runs.

DIRECTORY holds one run per arm and request seed, named ARM-SEED. A run counts up
to the last request that fits in the budget. An arm leads if it reaches more new
regions beyond the trivial floor on at least WINS seeds and over all of them."""

import argparse
import json
from collections import Counter
from dataclasses import dataclass
from pathlib import Path

VISIT = ("parent", "site", "seed", "intent")


def regions(coverage: dict | None) -> set[int]:
    """The regions of a complete profile. Before schema 6 they were a list."""
    if not coverage or not coverage["complete"]:
        return set()
    recorded = coverage["regions"]
    if isinstance(recorded, list):
        return set(recorded)
    bitmap = bytes.fromhex(recorded)
    return {i for i in range(8 * len(bitmap)) if bitmap[i // 8] >> i % 8 & 1}


@dataclass
class Run:
    attempts: list[dict]
    baseline: set[int]
    floor: dict
    catalog: list
    longest: int
    """The most output tokens of a request."""

    @classmethod
    def load(cls, directory: Path) -> "Run":
        def read(name: str):
            return json.loads((directory / name).read_text(encoding="utf-8"))

        # A run without a summary did not finish.
        read("summary.json")
        lines = (directory / "attempts.jsonl").read_text(encoding="utf-8").splitlines()
        seeds = [s for s in read("calibration.json")["seeds"] if s["admitted"]]
        return cls(
            attempts=[json.loads(line) for line in lines],
            baseline=set().union(*(regions(s["checked"]["coverage"]) for s in seeds)),
            floor=read("floor.json"),
            catalog=read("regions.json"),
            longest=read("run.json")["sampling"]["num_predict"],
        )

    def within(self, budget: float, k: float) -> list[dict]:
        """The first attempts whose cost, prompt plus k times output tokens, fits.

        A request without token counts costs an average prompt and the longest output."""
        tokens = [a["tokens"] for a in self.attempts]
        prompts = [t[0] for t in tokens if t]
        unknown = [sum(prompts) / len(prompts) if prompts else 0, self.longest]
        spent = 0.0
        for count, (prompt, output) in enumerate(t or unknown for t in tokens):
            spent += prompt + k * output
            if spent > budget:
                return self.attempts[:count]
        if spent == budget:
            return self.attempts
        raise SystemExit(f"a run cost only {spent:.0f}, less than the budget")

    def new(self, attempt: dict) -> set[int]:
        """The regions beyond the seeds that an accepted mutant reaches."""
        if attempt["disposition"] != "checked":
            return set()
        checked = attempt["checked"]
        if checked["official"]["verdict"] != "accepted":
            return set()
        return regions(checked["coverage"]) - self.baseline


def outcome(attempt: dict) -> str:
    if attempt["disposition"] == "checked":
        return attempt["checked"]["official"]["verdict"]
    return attempt["disposition"]


def measure(runs: list[Run], budget: float, k: float) -> dict:
    """An arm's measures for each request seed, and their unions over the seeds."""
    counts = {
        "requests": [],
        "beyond_floor": [],
        "without_largest_reply": [],
        "new": [],
    }
    union = {"beyond_floor": set(), "new": set(), "accepted_mutants": set()}
    outcomes = Counter()
    for run in runs:
        attempts = run.within(budget, k)
        new = [run.new(a) for a in attempts]
        beyond = [n - set(run.floor["regions"]) for n in new]
        others = (beyond[:i] + beyond[i + 1 :] for i in range(len(beyond)))
        counts["requests"].append(len(attempts))
        counts["new"].append(len(set().union(*new)))
        counts["beyond_floor"].append(len(set().union(*beyond)))
        counts["without_largest_reply"].append(
            min((len(set().union(*rest)) for rest in others), default=0)
        )
        union["new"].update(*new)
        union["beyond_floor"].update(*beyond)
        accepted = (a["mutant"] for a in attempts if outcome(a) == "accepted")
        union["accepted_mutants"].update(accepted)
        outcomes.update(map(outcome, attempts))
    sizes = {name: len(members) for name, members in union.items()}
    return {**counts, "union": sizes, "outcomes": dict(outcomes)}


def check_pairs(first: list[Run], second: list[Run]) -> None:
    """Paired runs differ only in what the model saw."""
    for seed, (a, b) in enumerate(zip(first, second, strict=True), start=1):
        visits = [[[x[key] for key in VISIT] for x in run.attempts] for run in (a, b)]
        if visits[0] != visits[1]:
            raise SystemExit(f"the visits of seed {seed} differ")
        if a.floor["regions"] != b.floor["regions"]:
            raise SystemExit(f"the floors of seed {seed} differ")
    runs = [*first, *second]
    if any(
        (r.catalog, r.baseline) != (runs[0].catalog, runs[0].baseline) for r in runs
    ):
        raise SystemExit("the runs differ in their kernel or seeds")


def compare(
    directory: Path, arms: list[str], seeds: int, budget: float, k: float, wins: int
) -> dict:
    runs = {
        arm: [Run.load(directory / f"{arm}-{s}") for s in range(1, seeds + 1)]
        for arm in arms
    }
    check_pairs(*runs.values())
    measures = {arm: measure(runs[arm], budget, k) for arm in arms}
    counts = [measures[arm]["beyond_floor"] for arm in arms]
    won = {
        arms[0]: sum(a > b for a, b in zip(*counts, strict=True)),
        arms[1]: sum(b > a for a, b in zip(*counts, strict=True)),
    }
    reached = {arm: measures[arm]["union"]["beyond_floor"] for arm in arms}
    leaders = [
        arm for arm in arms if won[arm] >= wins and reached[arm] > min(reached.values())
    ]
    return {"arms": measures, "seeds_won": won, "leader": next(iter(leaders), None)}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--arms", nargs=2, default=["minimal", "typed"])
    parser.add_argument("--seeds", type=int, default=10)
    parser.add_argument("--budget", type=float, required=True)
    parser.add_argument("--k", type=float, required=True)
    parser.add_argument("--wins", type=int, default=8)
    print(json.dumps(compare(**vars(parser.parse_args())), indent=2))


if __name__ == "__main__":
    main()

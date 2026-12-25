"""Compare what two arms made of the same visits, at the same inference cost.

DIRECTORY holds one run per arm and request seed, named ARM-SEED, with a fixed
corpus. Visits are grouped by intent and by whether a binder is in scope. In each
group, an arm's requests count in order until the cost of the cheaper arm is
spent. The floor is the rejections that constant replies give at any visited site.
The p-values are two-sided and come from swapping the arms, for all visits to a
parent at once, so that no single seed decides."""

import argparse
import json
import random
from collections import defaultdict
from collections.abc import Callable
from dataclasses import dataclass, replace
from itertools import accumulate
from pathlib import Path

VISIT = ("parent", "site", "seed", "intent")
SITES: dict[str, Callable[[int], bool]] = {
    "all sites": lambda binders: True,
    "no binder in scope": lambda binders: binders == 0,
    "a binder in scope": lambda binders: binders > 0,
}


@dataclass(frozen=True)
class Result:
    """What became of one arm's request."""

    cost: float
    elaborates: bool = False
    accepted: str | None = None
    """The mutant, if the official kernel accepts it."""
    rejection: frozenset[int] = frozenset()
    """The way to a rejection: the kernel regions that the rejected mutant's run
    reaches and its parent's does not."""


Visit = tuple[str, Result, Result]
"""A parent and what each arm made of the same request to edit it."""
Floor = set[frozenset[int]]
"""The ways to a rejection that constant replies take."""


def measures(results: list[Result], floor: Floor) -> dict[str, int]:
    ways = {r.rejection for r in results if r.rejection}
    return {
        "replies that elaborate": sum(r.elaborates for r in results),
        "accepted mutants": len({r.accepted for r in results if r.accepted}),
        "distinct rejections": len(ways),
        "distinct rejections above the floor": len(ways - floor),
    }


def regions(coverage: dict | None) -> frozenset[int]:
    """The regions of a complete profile."""
    if not coverage or not coverage["complete"]:
        return frozenset()
    bitmap = bytes.fromhex(coverage["regions"])
    return frozenset(i for i in range(8 * len(bitmap)) if bitmap[i // 8] >> i % 8 & 1)


@dataclass
class Run:
    visits: list[list]
    binders: list[int]
    results: list[Result]
    floor: Floor
    kernel: list

    @classmethod
    def load(cls, directory: Path, k: float) -> "Run":
        def read(name: str):
            return json.loads((directory / name).read_text(encoding="utf-8"))

        read("summary.json")  # A run without a summary did not finish.
        run = read("run.json")
        version = run.get("schema_version")
        if version != 7:  # Before 7, the floor was a set of regions.
            raise SystemExit(f"{directory}: unsupported run schema version {version}")
        lines = (directory / "attempts.jsonl").read_text(encoding="utf-8").splitlines()
        attempts = [json.loads(line) for line in lines]
        parents = {
            seed["sha256"]: regions(seed["checked"]["coverage"])
            for seed in read("calibration.json")["seeds"]
            if seed["admitted"]
        }
        # A request without token counts costs an average prompt and the longest output.
        prompts = [a["tokens"][0] for a in attempts if a["tokens"]]
        longest = run["sampling"]["num_predict"]
        unknown = [sum(prompts) / len(prompts) if prompts else 0, longest]

        def judged(row: dict) -> Result:
            match row["checked"]["official"]["verdict"]:
                case "accepted":
                    return Result(0, True, accepted=row["mutant"])
                case "rejected":
                    reached = regions(row["checked"]["coverage"])
                    return Result(0, True, rejection=reached - parents[row["parent"]])
            return Result(0, True)

        # A run checks a mutant once. A duplicate that it never checked is a seed.
        checked = {a["mutant"]: judged(a) for a in attempts if "checked" in a}

        def result(attempt: dict) -> Result:
            prompt, output = attempt["tokens"] or unknown
            elaborates = attempt["disposition"] in ("unchanged", "duplicate", "checked")
            made = checked.get(attempt.get("mutant"), Result(0, elaborates))
            return replace(made, cost=prompt + k * output)

        return cls(
            visits=[[a[key] for key in VISIT] for a in attempts],
            binders=[a["site"]["depth"] for a in attempts],
            results=[result(a) for a in attempts],
            floor={judged(c).rejection for c in read("floor.json") if "checked" in c},
            kernel=read("regions.json"),
        )


def counts(visits: list[Visit], floor: Floor) -> list[dict[str, int]]:
    """Every measure of both arms, within the cost of the cheaper one."""
    _, *arms = zip(*visits, strict=True)
    spent = [list(accumulate(r.cost for r in arm)) for arm in arms]
    budget = min(costs[-1] for costs in spent)
    within = [
        [r for r, cost in zip(arm, costs, strict=True) if cost <= budget]
        for arm, costs in zip(arms, spent, strict=True)
    ]
    return [measures(arm, floor) for arm in within]


def compare(visits: list[Visit], arms: list[str], floor: Floor, swaps: int) -> dict:
    first, second = counts(visits, floor)
    extreme = dict.fromkeys(first, 0)
    parents = sorted({parent for parent, _, _ in visits})
    rng = random.Random(0)
    for _ in range(swaps):
        kept = {parent for parent in parents if rng.random() < 0.5}
        swapped = [(p, a, b) if p in kept else (p, b, a) for p, a, b in visits]
        a, b = counts(swapped, floor)
        for name in extreme:
            seen = abs(second[name] - first[name])
            extreme[name] += abs(b[name] - a[name]) >= seen
    return {"visits": len(visits)} | {
        name: {
            arms[0]: first[name],
            arms[1]: second[name],
            "p": round((n + 1) / (swaps + 1), 4),
        }
        for name, n in extreme.items()
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--arms", nargs=2, default=["minimal", "typed"])
    parser.add_argument("--seeds", type=int, default=10)
    parser.add_argument("--k", type=float, required=True)
    parser.add_argument("--swaps", type=int, default=2000)
    options = parser.parse_args()
    runs = [
        [
            Run.load(options.directory / f"{arm}-{seed}", options.k)
            for arm in options.arms
        ]
        for seed in range(1, options.seeds + 1)
    ]
    if any(run.kernel != runs[0][0].kernel for pair in runs for run in pair):
        raise SystemExit("the runs differ in their kernel")
    floor = set().union(*(run.floor for pair in runs for run in pair)) - {frozenset()}
    groups = defaultdict(list)
    for seed, (first, second) in enumerate(runs, start=1):
        if first.visits != second.visits:
            raise SystemExit(f"the visits of seed {seed} differ")
        for (parent, *_, intent), binders, *pair in zip(
            first.visits, first.binders, first.results, second.results, strict=True
        ):
            for site, holds in SITES.items():
                if holds(binders):
                    groups["all intents", site].append((parent, *pair))
                    groups[intent, site].append((parent, *pair))
    compared = defaultdict(dict)
    for (goal, site), visits in sorted(groups.items()):
        compared[goal][site] = compare(visits, options.arms, floor, options.swaps)
    print(json.dumps({"floor": len(floor)} | compared, indent=2))


if __name__ == "__main__":
    main()

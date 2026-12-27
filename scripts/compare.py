"""Compare what two arms made of the same visits, at the same inference cost.

DIRECTORY holds one run per arm and request seed, named ARM-SEED, and the runs
agree on every other setting in `run.json`. Seeds take turns, and so do the
entries of each seed's lineage, so a request edits the same seed's lineage with
the same request seed and intent in both arms, even when their corpora grow
apart. Visits are grouped by intent and by whether a binder is in scope at the
site that each arm edits. In each group, an arm's requests count in order until
the cost of the cheaper arm is spent. A mutant's way starts from its parent's
whole program. The floor, if the runs measured it, is the rejections that
constant replies give at any visited site. The p-values are two-sided and come
from swapping the arms, for all visits to a seed's lineage at once, so that no
single seed decides."""

import argparse
import json
import random
from collections import defaultdict
from collections.abc import Callable, Sequence
from dataclasses import dataclass, replace
from itertools import accumulate
from pathlib import Path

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
    binders: int = 0
    """How many binders are in scope at the site that the request edits."""


Visit = tuple[str, Result | None, Result | None]
"""A seed and what each arm made of the same request to edit its lineage, if
the arm's site belongs to the group."""
Floor = set[frozenset[int]]
"""The ways to a rejection that constant replies take."""


def measures(results: list[Result], floor: Floor | None) -> dict[str, int]:
    ways = {r.rejection for r in results if r.rejection}
    counts = {
        "replies that elaborate": sum(r.elaborates for r in results),
        "accepted mutants": len({r.accepted for r in results if r.accepted}),
        "distinct rejections": len(ways),
    }
    if floor is not None:
        counts["distinct rejections above the floor"] = len(ways - floor)
    return counts


def regions(coverage: dict | None) -> frozenset[int]:
    """The regions of a complete profile."""
    if not coverage or not coverage["complete"]:
        return frozenset()
    bitmap = bytes.fromhex(coverage["regions"])
    return frozenset(i for i in range(8 * len(bitmap)) if bitmap[i // 8] >> i % 8 & 1)


@dataclass
class Run:
    settings: dict
    """`run.json` without the arm and the request seed."""
    visits: list[tuple[str, int, str]]
    """The seed whose lineage each request edits, its request seed and intent."""
    results: list[Result]
    floor: Floor | None

    @classmethod
    def load(cls, directory: Path, k: float) -> "Run":
        def read(name: str):
            return json.loads((directory / name).read_text(encoding="utf-8"))

        read("summary.json")  # A run without a summary did not finish.
        run = read("run.json")
        version = run.get("schema_version")
        if version not in (7, 8, 9):
            raise SystemExit(f"{directory}: unsupported run schema version {version}")
        lines = (directory / "attempts.jsonl").read_text(encoding="utf-8").splitlines()
        attempts = [json.loads(line) for line in lines]
        parents = {
            seed["sha256"]: regions(seed["checked"]["coverage"])
            for seed in read("calibration.json")["seeds"]
            if seed["admitted"]
        }
        lineage = {parent: parent for parent in parents}
        # A mutant joins the corpus before any request edits it.
        for a in attempts:
            if a["admitted"]:
                parents[a["mutant"]] = regions(a.get("whole", a["checked"])["coverage"])
                lineage[a["mutant"]] = lineage[a["parent"]]
        # A request without token counts costs an average prompt and the longest output.
        prompts = [a["tokens"][0] for a in attempts if a["tokens"]]
        longest = run["sampling"]["num_predict"]
        unknown = [sum(prompts) / len(prompts) if prompts else 0, longest]

        def judged(row: dict, checked: dict) -> Result:
            """What the check of `row`'s mutant makes of `row`'s request."""
            match checked["official"]["verdict"]:
                case "accepted":
                    return Result(0, True, accepted=row["mutant"])
                case "rejected":
                    reached = regions(checked["coverage"])
                    return Result(0, True, rejection=reached - parents[row["parent"]])
            return Result(0, True)

        # A run checks a mutant once, but a repeat can come from another parent,
        # which its way starts from. A duplicate that it never checked is a seed.
        checks = {a["mutant"]: a["checked"] for a in attempts if "checked" in a}

        def result(attempt: dict) -> Result:
            prompt, output = attempt["tokens"] or unknown
            elaborates = attempt["disposition"] in ("unchanged", "duplicate", "checked")
            mutant = attempt.get("mutant")
            made = (
                judged(attempt, checks[mutant])
                if mutant in checks
                else Result(0, elaborates)
            )
            binders = attempt["site"]["depth"]
            return replace(made, cost=prompt + k * output, binders=binders)

        floor = None
        if version < 9 or run["floor"]:
            floor = {
                judged(c, c["checked"]).rejection
                for c in read("floor.json")
                if "checked" in c
            }
        return cls(
            settings={k: v for k, v in run.items() if k not in ("arm", "seed")},
            visits=[(lineage[a["parent"]], a["seed"], a["intent"]) for a in attempts],
            results=[result(a) for a in attempts],
            floor=floor,
        )


def counts(visits: Sequence[Visit], floor: Floor | None) -> list[dict[str, int]]:
    """Every measure of both arms, within the cost of the cheaper one."""
    _, *visited = zip(*visits, strict=True)
    arms = [[r for r in arm if r is not None] for arm in visited]
    spent = [list(accumulate(r.cost for r in arm)) for arm in arms]
    budget = min(costs[-1] if costs else 0 for costs in spent)
    within = [
        [r for r, cost in zip(arm, costs, strict=True) if cost <= budget]
        for arm, costs in zip(arms, spent, strict=True)
    ]
    return [measures(arm, floor) for arm in within]


def compare(
    visits: Sequence[Visit], arms: list[str], floor: Floor | None, swaps: int
) -> dict:
    first, second = counts(visits, floor)
    extreme = dict.fromkeys(first, 0)
    seeds = sorted({seed for seed, _, _ in visits})
    rng = random.Random(0)
    for _ in range(swaps):
        kept = {seed for seed in seeds if rng.random() < 0.5}
        swapped = [(s, a, b) if s in kept else (s, b, a) for s, a, b in visits]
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
    settings = runs[0][0].settings
    floors = []
    for run in (run for pair in runs for run in pair):
        keys = settings.keys() | run.settings.keys()
        if differ := sorted(k for k in keys if settings.get(k) != run.settings.get(k)):
            raise SystemExit(f"the runs differ in {', '.join(differ)}")
        if run.floor is not None:
            floors.append(run.floor)
    floor = set().union(*floors) - {frozenset()} if floors else None
    groups = defaultdict(list)
    for seed, (first, second) in enumerate(runs, start=1):
        if first.visits != second.visits:
            raise SystemExit(f"the visits of seed {seed} differ")
        for (lineage, _, intent), *pair in zip(
            first.visits, first.results, second.results, strict=True
        ):
            for site, holds in SITES.items():
                kept = [result if holds(result.binders) else None for result in pair]
                if kept != [None, None]:
                    groups["all intents", site].append((lineage, *kept))
                    groups[intent, site].append((lineage, *kept))
    compared = defaultdict(dict)
    for (goal, site), visits in sorted(groups.items()):
        compared[goal][site] = compare(visits, options.arms, floor, options.swaps)
    size = len(floor) if floor is not None else None
    print(json.dumps({"floor": size} | compared, indent=2))


if __name__ == "__main__":
    main()

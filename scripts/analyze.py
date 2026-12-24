"""Summarize recorded kernel errors and checking costs for a run."""

import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path
from statistics import median_high


def measurements(checked: dict) -> tuple[float, int | None, str | None]:
    """Keep the official measurements without retaining each profile's region list."""
    seconds = checked["official"]["seconds"]
    coverage = checked["coverage"]
    executions = coverage["executions"] if coverage and coverage["complete"] else None
    return seconds, executions, checked.get("kernel_error")


def diagnostics(samples: list[tuple[float, int | None, str | None]]) -> dict:
    seconds = [s for s, _, _ in samples]
    executions = [n for _, n, _ in samples if n is not None]
    return {
        "kernel_errors": Counter(e for _, _, e in samples if e is not None),
        "official_seconds_median": median_high(seconds) if seconds else None,
        "official_seconds_max": max(seconds, default=None),
        "kernel_executions_median": median_high(executions) if executions else None,
        "kernel_executions_max": max(executions, default=None),
    }


def analyze(directory: Path) -> dict:
    run = json.loads((directory / "run.json").read_text(encoding="utf-8"))
    version = run.get("schema_version")
    if version not in (2, 3, 4, 5):
        raise ValueError(f"unsupported run schema version {version}")

    samples, intents = [], defaultdict(list)
    with (directory / "attempts.jsonl").open(encoding="utf-8") as lines:
        for line in lines:
            attempt = json.loads(line)
            group = intents[attempt["intent"]]
            if (checked := attempt["checked"]) is not None:
                sample = measurements(checked)
                samples.append(sample)
                group.append(sample)

    report = diagnostics(samples)
    report["intents"] = {
        intent: diagnostics(group) for intent, group in intents.items()
    }
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    print(json.dumps(analyze(parser.parse_args().run), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()

"""Summarize recorded kernel errors and checking costs for a run."""

import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path
from statistics import median_high


def measurements(checked, version):
    """Keep the official measurements without retaining each profile's region list."""
    if version == 1 and "official" not in checked:
        # Positional runs always put official Lean first.
        if len(checked["verdicts"]) != 3 or len(checked["seconds"]) != 3:
            raise ValueError("expected three positional checker results")
        seconds = checked["seconds"][0]
    else:
        seconds = checked["official"]["seconds"]

    executions = None
    coverage = checked.get("coverage") if version == 1 else checked["coverage"]
    if coverage and coverage["complete"]:
        executions = (
            coverage.get("executions") if version == 1 else coverage["executions"]
        )
    return seconds, executions, checked.get("kernel_error")


def diagnostics(samples):
    seconds = [s for s, _, _ in samples]
    executions = [n for _, n, _ in samples if n is not None]
    return {
        "kernel_errors": Counter(e for _, _, e in samples if e is not None),
        "official_seconds_median": median_high(seconds) if seconds else None,
        "official_seconds_max": max(seconds, default=None),
        "kernel_executions_median": median_high(executions) if executions else None,
        "kernel_executions_max": max(executions, default=None),
    }


def analyze(directory: Path):
    run = json.loads((directory / "run.json").read_text(encoding="utf-8"))
    version = run.get("schema_version", 1)
    if version not in (1, 2, 3):
        raise ValueError(f"unsupported run schema version {version}")

    samples, intents = [], defaultdict(list)
    with (directory / "attempts.jsonl").open(encoding="utf-8") as lines:
        for line in lines:
            attempt = json.loads(line)
            intent = attempt.get("intent") if version == 1 else attempt["intent"]
            group = intents[intent] if intent is not None else None
            if (checked := attempt["checked"]) is not None:
                sample = measurements(checked, version)
                samples.append(sample)
                if group is not None:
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

"""Summarize recorded kernel errors and checking costs for a run."""

import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path
from statistics import median_high


def read_attempts(directory):
    """Yield attempts with checker results named as in the current run format."""
    run = json.loads((directory / "run.json").read_text(encoding="utf-8"))
    version = run.get("schema_version", 1)
    if version not in (1, 2):
        raise ValueError(f"unsupported run schema version {version}")

    with (directory / "attempts.jsonl").open(encoding="utf-8") as lines:
        for line in lines:
            attempt = json.loads(line)
            checked = attempt["checked"]
            if checked is not None and "official" not in checked:
                if version != 1:
                    raise ValueError("expected named checker results")
                verdicts = checked.pop("verdicts")
                times = checked.pop("seconds")
                if len(verdicts) != 3 or len(times) != 3:
                    raise ValueError("expected three positional checker results")
                official, nanoda, con_leche = (
                    {"verdict": verdict, "seconds": seconds}
                    for verdict, seconds in zip(verdicts, times)
                )
                checked["official"] = official
                checked["comparisons"] = {"nanoda": nanoda, "con-leche": con_leche}
            yield attempt


def diagnostics(checks):
    seconds = [check["official"]["seconds"] for check in checks]
    executions = [
        coverage["executions"]
        for check in checks
        if (coverage := check["coverage"]) and coverage["complete"]
    ]
    return {
        "kernel_errors": Counter(
            check["kernel_error"]
            for check in checks
            if check.get("kernel_error") is not None
        ),
        "official_seconds_median": median_high(seconds) if seconds else None,
        "official_seconds_max": max(seconds, default=None),
        "kernel_executions_median": median_high(executions) if executions else None,
        "kernel_executions_max": max(executions, default=None),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    checks, intents = [], defaultdict(list)
    for attempt in read_attempts(parser.parse_args().run):
        group = intents[attempt["intent"]]
        if (checked := attempt["checked"]) is not None:
            checks.append(checked)
            group.append(checked)
    report = diagnostics(checks)
    report["intents"] = {
        intent: diagnostics(group) for intent, group in intents.items()
    }
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()

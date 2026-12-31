"""Measure the price of an output token in prompt tokens from an Ollama log.

Usage: python scripts/calibrate.py LOG [RUN ...]

With run directories, k_per_counted_prompt_token includes cached prompt
tokens in the cost comparison. Undefined ratios are reported as null.
"""

import argparse
import json
import re
from pathlib import Path

TIMING = re.compile(
    r"\b(prompt\s+)?eval time\s*=\s*(\d+(?:\.\d+)?)\s*ms\s*/\s*(\d+)\s+tokens?\b"
)


def ratio(numerator: float | None, denominator: float | None) -> float | None:
    if numerator is None or not denominator:
        return None
    return numerator / denominator


def calibrate(log: Path, runs: list[Path]) -> dict:
    requests = processed = output = 0
    prompt_ms = output_ms = 0.0
    with log.open(encoding="utf-8") as lines:
        for line in lines:
            if match := TIMING.search(line):
                prompt, ms, tokens = match.groups()
                if prompt:
                    prompt_ms += float(ms)
                    processed += int(tokens)
                else:
                    requests += 1
                    output_ms += float(ms)
                    output += int(tokens)
    if not requests:
        raise SystemExit(f"{log}: no timing lines for output tokens")

    per_prompt = ratio(prompt_ms, processed)
    per_output = ratio(output_ms, output)
    report = {
        "requests": requests,
        "processed_prompt_tokens": processed,
        "ms_per_processed_prompt_token": per_prompt,
        "output_tokens": output,
        "ms_per_output_token": per_output,
        "k_per_processed_prompt_token": ratio(per_output, per_prompt),
    }
    if runs:
        counted = run_output = 0
        for run in runs:
            summary = json.loads((run / "summary.json").read_text(encoding="utf-8"))
            counted += summary["prompt_tokens"]
            run_output += summary["output_tokens"]
        if run_output != output:
            raise SystemExit(
                f"output tokens differ: {run_output} in runs, {output} in log"
            )
        per_counted = ratio(prompt_ms, counted)
        report.update(
            counted_prompt_tokens=counted,
            cached_share=ratio(counted - processed, counted),
            ms_per_counted_prompt_token=per_counted,
            k_per_counted_prompt_token=ratio(per_output, per_counted),
        )
    return {
        key: round(value, 3) if isinstance(value, float) else value
        for key, value in report.items()
    }


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("runs", type=Path, nargs="*", metavar="RUN")
    args = parser.parse_args(argv)
    print(json.dumps(calibrate(args.log, args.runs), indent=2))


if __name__ == "__main__":
    main()

"""Offline checks for the run analyzer."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ANALYZER = Path(__file__).with_name("analyze.py")


def analyze(run, attempts):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "run.json").write_text(json.dumps(run), encoding="utf-8")
        (root / "attempts.jsonl").write_text(
            "".join(json.dumps(a) + "\n" for a in attempts), encoding="utf-8"
        )
        return json.loads(
            subprocess.check_output(
                [sys.executable, ANALYZER, root], stderr=subprocess.PIPE
            )
        )


class AnalyzeTests(unittest.TestCase):
    def test_rejects_unsupported_schema_version(self) -> None:
        with self.assertRaises(subprocess.CalledProcessError):
            analyze({"schema_version": 1}, [])

    def test_only_complete_profiles_contribute_work(self) -> None:
        def attempt(seconds: int, count: int, complete: bool, error: str | None = None):
            return {
                "intent": "cost",
                "checked": {
                    "official": {
                        "seconds": seconds,
                        "verdict": "accepted" if complete else "timeout",
                    },
                    "comparisons": {},
                    "kernel_error": error,
                    "coverage": {"complete": complete, "executions": count},
                },
            }

        attempts: list[dict] = [
            attempt(1, 0, True, "type mismatch"),
            attempt(2, 5, True),
            attempt(3, 8, True),
            attempt(10, 99, False),
            {"intent": "same", "reply": "Prop", "checked": None},
            {"intent": "same", "reply": "Prop", "disposition": "unchanged"},
        ]
        for version in range(2, 10):
            with self.subTest(version=version):
                if version >= 8:
                    attempts[1]["admitted"] = True
                    attempts[1]["whole"] = attempt(20, 42, True)["checked"]
                report = analyze({"schema_version": version}, attempts)
                self.assertEqual(report["kernel_errors"], {"type mismatch": 1})
                self.assertEqual(report["official_seconds_median"], 3)
                self.assertEqual(report["kernel_executions_median"], 5)
                intents = report["intents"]
                self.assertEqual(intents["cost"]["kernel_executions_max"], 8)
                self.assertIsNone(intents["same"]["official_seconds_max"])

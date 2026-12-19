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
        return json.loads(subprocess.check_output([sys.executable, ANALYZER, root]))


class AnalyzeTests(unittest.TestCase):
    def test_early_runs_without_intents_or_work_counts(self):
        check = {
            "verdicts": ["rejected", "check_panic", "rejected"],
            "seconds": [2, 9, 7],
            "kernel_error": "type mismatch",
        }
        report = analyze({}, [{"checked": check}])
        self.assertEqual(report["intents"], {})
        self.assertEqual(report["kernel_errors"], {"type mismatch": 1})
        self.assertEqual(report["official_seconds_max"], 2)
        self.assertIsNone(report["kernel_executions_max"])

        check["coverage"] = {"complete": True, "regions": [1, 2]}
        report = analyze({}, [{"intent": "near", "checked": check}])
        self.assertIsNone(report["intents"]["near"]["kernel_executions_median"])

    def test_only_complete_profiles_contribute_work(self):
        def attempt(seconds, count, complete):
            return {
                "intent": "cost",
                "checked": {
                    "official": {
                        "seconds": seconds,
                        "verdict": "accepted" if complete else "timeout",
                    },
                    "comparisons": {},
                    "coverage": {"complete": complete, "executions": count},
                },
            }

        attempts = [
            attempt(1, 0, True),
            attempt(2, 5, True),
            attempt(3, 8, True),
            attempt(10, 99, False),
            {"intent": "same", "reply": "Prop", "checked": None},
        ]
        for version in (2, 3):
            with self.subTest(version=version):
                report = analyze({"schema_version": version}, attempts)
                self.assertEqual(report["official_seconds_median"], 3)
                self.assertEqual(report["kernel_executions_median"], 5)
                intents = report["intents"]
                self.assertEqual(intents["cost"]["kernel_executions_max"], 8)
                self.assertIsNone(intents["same"]["official_seconds_max"])

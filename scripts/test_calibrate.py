"""Offline checks for calibration from Ollama timing lines."""

import json
import tempfile
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path

import calibrate

LOG = """server listening
slot print_timing: id  0 | task 0 | prompt eval time = 10.00 ms / 3 tokens
slot print_timing: id  0 | task 0 |        eval time = 10.00 ms / 1 token
slot print_timing: id  0 | task 0 |       total time = 20.00 ms / 4 tokens
slot print_timing: id  0 | task 1 | prompt eval time =  2.00 ms / 4 tokens
slot print_timing: id  0 | task 1 | eval time = 40.00 ms / 5 tokens (10.00 ms per token)
"""


class CalibrateTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.log = self.root / "ollama.log"
        self.log.write_text(LOG, encoding="utf-8")

    def write_run(self, name: str, prompt: int, output: int) -> Path:
        run = self.root / name
        run.mkdir()
        summary = {"prompt_tokens": prompt, "output_tokens": output}
        (run / "summary.json").write_text(json.dumps(summary), encoding="utf-8")
        return run

    def report(self, *runs: Path) -> dict:
        with redirect_stdout(StringIO()) as stdout:
            calibrate.main([str(self.log), *map(str, runs)])
        return json.loads(stdout.getvalue())

    def test_ratios_use_totals_before_rounding(self) -> None:
        self.assertEqual(
            self.report(),
            {
                "requests": 2,
                "processed_prompt_tokens": 7,
                "ms_per_processed_prompt_token": 1.714,
                "output_tokens": 6,
                "ms_per_output_token": 8.333,
                "k_per_processed_prompt_token": 4.861,
            },
        )

    def test_zero_tokens_still_contribute_time(self) -> None:
        self.log.write_text(
            LOG + "prompt eval time = 2 ms / 0 tokens\neval time = 4 ms / 0 tokens\n",
            encoding="utf-8",
        )
        report = self.report()
        self.assertEqual(report["requests"], 3)
        self.assertEqual(report["ms_per_processed_prompt_token"], 2)
        self.assertEqual(report["ms_per_output_token"], 9)

    def test_no_processed_tokens(self) -> None:
        self.log.write_text(
            "prompt eval time = 2 ms / 0 tokens\neval time = 4 ms / 1 token\n",
            encoding="utf-8",
        )
        report = self.report(self.write_run("a", 5, 1))
        self.assertIsNone(report["ms_per_processed_prompt_token"])
        self.assertIsNone(report["k_per_processed_prompt_token"])
        self.assertEqual(report["cached_share"], 1)
        self.assertEqual(report["k_per_counted_prompt_token"], 10)

    def test_runs_count_cached_tokens(self) -> None:
        report = self.report(self.write_run("a", 8, 1), self.write_run("b", 10, 5))
        self.assertEqual(report["counted_prompt_tokens"], 18)
        self.assertEqual(report["cached_share"], 0.611)
        self.assertEqual(report["ms_per_counted_prompt_token"], 0.667)
        self.assertEqual(report["k_per_counted_prompt_token"], 12.5)

    def test_rejects_mismatched_output(self) -> None:
        with self.assertRaisesRegex(SystemExit, "output tokens differ"):
            self.report(self.write_run("a", 18, 7))

    def test_rejects_log_without_timings(self) -> None:
        self.log.write_text("server listening\n", encoding="utf-8")
        with self.assertRaisesRegex(SystemExit, "no timing lines"):
            self.report()

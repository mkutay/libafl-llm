import io
import json
import os
import re
import tempfile
import unittest
from contextlib import chdir, nullcontext, redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

import start


def response(*records: dict) -> io.BytesIO:
    return io.BytesIO(b"".join(json.dumps(row).encode() + b"\n" for row in records))


def tags(digest: str = start.DIGEST) -> io.BytesIO:
    return response({"models": [{"name": start.MODEL, "digest": digest}]})


def layer(done: int) -> dict:
    return {
        "status": "pulling",
        "digest": "sha256:abcdef1234567",
        "total": 100_000_000,
        "completed": done * 1_000_000,
    }


class StartTests(unittest.TestCase):
    def setUp(self) -> None:
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.enterContext(patch.object(start, "PROC", Path("proc")))
        self.enterContext(
            patch.dict(os.environ, {"CONTAINER_ID": "", "CONTAINER_API_KEY": ""})
        )
        Path("proc/1").mkdir(parents=True)
        Path("runs").mkdir()
        self.log = self.enterContext(redirect_stdout(io.StringIO()))
        self.http = Mock()
        self.spawn = Mock()
        self.spawn.return_value.pid = 55
        self.clock = Mock(return_value=0)
        self.sleep = Mock()
        self.ollama = start.Ollama(self.http, self.clock, self.sleep, self.spawn)

    def test_compact_progress(self) -> None:
        self.clock.side_effect = [0, 1, 10, 31, 40, 41]
        self.http.side_effect = [
            tags("wrong"),
            response(layer(0), layer(5), layer(30), layer(100), {"status": "success"}),
            tags(),
        ]
        self.ollama.ensure_model()
        lines = self.log.getvalue().splitlines()
        self.assertEqual(len(lines), 3)
        self.assertIn("30.0% 1.00 MB/s", lines[1])
        self.assertIn("100.0%", lines[2])
        req = self.http.call_args_list[1].args[0]
        self.assertEqual(req.full_url, start.API + "pull")
        self.assertEqual(json.loads(req.data), {"model": start.MODEL, "stream": True})

    def test_resume_stalled_pull(self) -> None:
        self.clock.side_effect = [0, 1, 100, 181, 182, 183, 184]
        stream = response(layer(3), layer(3), layer(3))
        self.http.side_effect = [
            tags(""),
            stream,
            response(layer(100), {"status": "success"}),
            tags(),
        ]
        self.ollama.ensure_model()
        self.assertTrue(stream.closed)
        self.assertIn("resuming", self.log.getvalue())
        self.assertEqual(
            [c.args[0].full_url for c in self.http.call_args_list],
            [start.API + s for s in ("tags", "pull", "pull", "tags")],
        )

    def test_resume_early_end(self) -> None:
        self.http.side_effect = [
            tags(""),
            response(layer(100)),
            response({"status": "success"}),
            tags(),
        ]
        self.ollama.ensure_model()
        self.assertEqual(
            [
                (c.args[0].get_method(), c.args[0].full_url)
                for c in self.http.call_args_list
            ],
            [
                ("GET", start.API + "tags"),
                ("POST", start.API + "pull"),
                ("POST", start.API + "pull"),
                ("GET", start.API + "tags"),
            ],
        )

    def test_stall_limit(self) -> None:
        self.http.side_effect = [tags(""), response(), *([TimeoutError()] * 5)]
        with self.assertRaisesRegex(start.Failure, "five retries"):
            self.ollama.ensure_model()
        self.assertEqual(self.http.call_count, 7)

    def test_cached_model(self) -> None:
        self.http.return_value = tags()
        self.ollama.ensure_model()
        self.http.assert_called_once()

    def test_wrong_digest_and_server_error(self) -> None:
        self.http.side_effect = [
            tags(""),
            response({"status": "success"}),
            tags("incorrect"),
        ]
        with self.assertRaisesRegex(start.Failure, "incorrect"):
            self.ollama.ensure_model()
        self.http.side_effect = [tags(""), response({"error": "disk full"})]
        with self.assertRaisesRegex(start.Failure, "disk full"):
            self.ollama.ensure_model()

    def test_warm(self) -> None:
        self.http.side_effect = [
            response({"load_duration": 2_500_000_000}),
            response({"models": [{"model": start.MODEL, "size": 10, "size_vram": 9}]}),
        ]
        self.assertEqual(self.ollama.warm(), "load 2.50 s, 90.0% in GPU memory")
        req = self.http.call_args_list[0].args[0]
        self.assertEqual(req.get_method(), "POST")
        self.assertEqual(req.full_url, start.API + "generate")
        self.assertEqual(
            json.loads(req.data),
            {
                "model": start.MODEL,
                "prompt": "",
                "stream": False,
                "keep_alive": -1,
                "options": {"num_ctx": 8192},
            },
        )

    def test_warm_context_matches_fuzzer(self) -> None:
        main = (Path(__file__).parent.parent / "src" / "main.rs").read_text()
        match = re.search(r'#\[arg\(long, default_value = "(\d+)"\)\]\s*num_ctx:', main)
        assert match is not None
        self.assertEqual(int(match.group(1)), start.NUM_CTX)

    def test_serve(self) -> None:
        self.http.side_effect = [
            ConnectionRefusedError(),
            response({"version": "0.40"}),
        ]
        self.assertEqual(self.ollama.serve(), "0.40")
        self.assertEqual(Path("runs/ollama.pid").read_text().strip(), "55")
        self.assertEqual(self.spawn.call_args.args[0], ["ollama", "serve"])
        self.assertTrue(self.spawn.call_args.kwargs["start_new_session"])

    def test_prepare(self) -> None:
        Path("proc/cpuinfo").write_text("model name : Test CPU\n")
        Path("proc/meminfo").write_text("MemTotal: 2097152 kB\n")
        Path("runs/start.failed").touch()
        runner = Mock()
        runner.return_value.stdout = "tool output"
        ollama = Mock()
        ollama.spawn = self.spawn
        ollama.serve.return_value = "0.40"
        ollama.warm.return_value = "load 2 s"
        with patch.dict(
            os.environ, {"LIBAFL_LLM_LEAN": "/lean", "OLLAMA_NUM_PARALLEL": "1"}
        ):
            start.prepare("image-tag", 3, ollama, runner)
            Path("proc/55").mkdir()
            Path("proc/55/cmdline").write_bytes(b"python3\0scripts/start.py\0watch\0")
            start.prepare("image-tag", 3, ollama, runner)
        programs = {call.args[0][0] for call in runner.call_args_list}
        self.assertIn("/lean/bin/lean", programs)
        self.spawn.assert_called_once()
        self.assertTrue(Path("runs/start.done").exists())
        self.assertFalse(Path("runs/start.failed").exists())
        record = Path("runs/host.txt").read_text()
        for field in (
            "image-tag",
            "Test CPU",
            "2.0 GiB",
            "OLLAMA_NUM_PARALLEL=1",
            start.DIGEST,
            "load 2 s",
        ):
            self.assertIn(field, record)
        ollama.warm.side_effect = start.Failure("load failed")
        with self.assertRaises(start.Failure):
            start.prepare("image-tag", 3, ollama, runner)
        self.assertFalse(Path("runs/start.done").exists())
        self.assertIn("load failed", Path("runs/start.failed").read_text())

    def test_live_jobs_and_ssh(self) -> None:
        Path("runs/test.pid").write_text("42")
        self.assertIsNone(start.activity(0))
        Path("proc/42").mkdir()
        cmd = Path("proc/42/cmdline")
        cmd.write_bytes(b"bash\0-c\0bash -l runs/test.sh\0")
        self.assertEqual(start.activity(0), "job test")
        Path("runs/test.exit").write_text("0\n")
        self.assertIsNone(start.activity(float("inf")))
        Path("runs/test.exit").write_text("")
        self.assertEqual(start.activity(0), "job test")
        Path("runs/test.exit").unlink()
        cmd.write_bytes(b"bash\0runs/other.sh\0")
        self.assertIsNone(start.activity(0))
        cmd.write_bytes(b"sshd: root@pts/3")
        self.assertEqual(start.activity(0), "interactive SSH")

    def test_recent_activity(self) -> None:
        for filename in (".active", "start.done", "foo.exit"):
            path = Path("runs") / filename
            path.touch()
            os.utime(path, (500, 500))
            self.assertTrue(start.activity(499))
            self.assertIsNone(start.activity(501))

    def test_idle_stop(self) -> None:
        Path("proc/1/environ").write_bytes(
            b"PATH=/bin\0CONTAINER_API_KEY=fake=value\0CONTAINER_ID=42\0"
        )
        Path("runs/.active").touch()
        os.utime("runs/.active", (100, 100))
        self.clock.side_effect = [3699, 3999]
        self.http.return_value = nullcontext(Mock(status=200))
        start.watch(1, self.http, self.clock, self.sleep)
        self.sleep.assert_called_once_with(300)
        req = self.http.call_args.args[0]
        self.assertEqual(req.full_url, "https://console.vast.ai/api/v0/instances/42/")
        self.assertEqual(req.get_method(), "PUT")
        self.assertEqual(req.get_header("Authorization"), "Bearer fake=value")
        self.assertEqual(json.loads(req.data), {"state": "stopped"})
        self.assertIn("HTTP 200", self.log.getvalue())
        self.assertNotIn("fake=value", self.log.getvalue())

    def test_missing_credentials(self) -> None:
        start.watch(1, self.http, self.clock, self.sleep)
        self.http.assert_not_called()
        self.assertIn("disabled", self.log.getvalue())

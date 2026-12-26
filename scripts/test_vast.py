import argparse
import io
import json
import os
import re
import shlex
import signal
import subprocess
import tempfile
import unittest
from contextlib import chdir, redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

import requests
from vastai.sdk import VastAI

import vast


class Runner:
    def __init__(self) -> None:
        self.calls: list[list[str]] = []
        self.scripts: list[str] = []
        self.inputs: list[str] = []
        self.polls = ["ready\nbuilt 0"]
        self.outages = 0
        self.jobs: str | None = None
        self.waits: list[str] | None = ["done 0 dir"]
        self.copies: list[int] = []
        self.changes = ""
        self.key_ok = True
        self.agent = ""
        self.version = "3.2.7"
        self.token = ""
        self.lost_reply = False
        self.clash = False

    def __call__(self, args: list[str], **kwargs: object) -> vast.Result:
        self.calls.append(args)

        def result(code: int = 0, out: str = "", err: str = "") -> vast.Result:
            return subprocess.CompletedProcess(args, code, out, err)

        match args[0]:
            case "ssh-keygen":
                return result(0 if self.key_ok else 1)
            case "ssh-add":
                return result(out=self.agent)
            case "git":
                return result(
                    out={
                        "rev-parse": "abc\n",
                        "ls-files": "file\0",
                        "status": " M file\n",
                        "diff": "patch\n",
                    }[args[1]]
                )
            case "rsync":
                if "--version" in args:
                    return result(
                        out=f"rsync  version {self.version}  protocol version 31"
                    )
                if "--from0" in args:
                    assert kwargs["input"] == "file\0"
                    return result()
                code = self.copies.pop(0) if self.copies else 0
                return result(code, self.changes if "--dry-run" in args else "")
            case "ssh":
                if "-O" in args:
                    return result()
            case _:
                raise AssertionError(args)
        words = shlex.split(args[-1])
        assert words[:5] == ["cd", vast.REMOTE, "&&", "bash", "-lc"]
        script = words[5]
        assert "touch runs/.active" in script
        if script not in self.scripts:
            subprocess.run(["bash", "-n", "-c", script], check=True)
        self.scripts.append(script)
        failed = result(255, err="Welcome to vast.ai.\nHave fun!\nconnection refused")
        if self.outages:
            self.outages -= 1
            return failed

        def job_script(data: str = "") -> vast.Result:
            # Run the job logic with a fake process table and no detached workload.
            stubs = "flock() { :; }\nsetsid() { :; }\n"
            return subprocess.run(
                ["bash", "-c", stubs + script.replace("/proc/", "proc/")],
                check=False,
                input=data,
                text=True,
                capture_output=True,
            )

        if "setsid nohup bash -c 'echo $$" in script:
            self.inputs.append(str(kwargs["input"]))
            self.token = re.findall(r"echo ([a-f0-9]+) > runs/.jobs/", script)[0]
            if self.lost_reply:
                return failed
            return job_script(self.inputs[-1])
        if "/token" in script:
            return result(out="someone-else" if self.clash else self.token)
        if "echo ready" in script or 'echo "built ' in script:
            return result(out=self.polls.pop(0))
        if "tail -n 30" in script:
            return result(out="compiler diagnostic")
        if "unknown job" in script:
            if self.waits is None:
                return job_script()
            line = self.waits.pop(0)
            return result(out=line if line.startswith("done ") else "log " + line)
        if "echo end" in script:
            return job_script() if self.jobs is None else result(out=self.jobs)
        if "watchdog.log" in script:
            return result(out="active: recent job")
        return result()


class ImageTests(unittest.TestCase):
    def test_the_image_holds_the_pinned_nightly(self) -> None:
        scripts = Path(__file__).parent
        tag = (scripts.parent / "lean-toolchain").read_text().strip().rpartition(":")[2]
        dockerfile = (scripts / "Dockerfile").read_text()
        # A nightly's version is the next release's, followed by the tag.
        self.assertRegex(dockerfile, rf"\nARG LEAN_VERSION=[0-9.]+-{re.escape(tag)}\n")


class SessionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.enterContext(chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.enterContext(
            patch.dict(
                os.environ,
                {
                    "VAST_IMAGE": "test",
                    "VAST_KEY": "key",
                    "VAST_DISK": "50",
                    "VAST_LOGIN": "",
                    "VAST_QUERY": vast.QUERY,
                },
            )
        )
        self.out = self.enterContext(redirect_stdout(io.StringIO()))
        self.err = self.enterContext(redirect_stderr(io.StringIO()))
        self.sdk = Mock(spec=VastAI)
        self.sdk.search_offers.return_value = [
            {"id": 3, "dph_total": 1.2},
            {
                "id": 4,
                "dph_total": 0.4,
                "storage_total_cost": 0.06,
                "inet_down_cost": 0.0156,
            },
        ]
        self.sdk.show_user.return_value = {"credit": "9.95"}
        self.sdk.create_instance.return_value = {"new_contract": 42}
        self.sdk.show_instances.return_value = []
        self.running = {
            "id": 42,
            "actual_status": "running",
            "public_ipaddr": "direct",
            "ports": {"22/tcp": [{"HostPort": "2301"}]},
            "ssh_host": "proxy",
            "ssh_port": 22,
        }
        self.sdk.show_instance.return_value = self.running
        self.runner = Runner()
        self.elapsed = 0.0
        self.session = vast.Session(
            self.sdk,
            self.runner,
            self.sleep,
            lambda: self.elapsed,
            lambda: 100000 + self.elapsed,
        )

    def sleep(self, seconds: float) -> None:
        self.elapsed += seconds

    def cli(self, *args: str) -> int:
        return self.session.dispatch(vast.parser().parse_args(args))

    def saved(self) -> None:
        vast.STATE.mkdir(parents=True)
        vast.INSTANCE.write_text(
            json.dumps(
                {
                    "id": 42,
                    "offer": {},
                    "image": "tools",
                    "created": 90000,
                    "idle_hours": 3,
                    "credit": 10.5,
                }
            )
        )
        vast.ADDRESS.write_text("old 123")

    def test_up_parallel(self) -> None:
        self.runner.polls = [
            "prepare pulling\nbuild compiling",
            "prepare pulling\nbuilt 0",
            "ready",
        ]
        self.cli("up", "--idle-hours", "2")
        self.assertEqual(self.elapsed, 60)
        self.assertEqual(self.out.getvalue().count("pulling"), 1)
        self.assertIn("$0.0156/GB", self.out.getvalue())
        self.sdk.search_offers.assert_called_once_with(
            vast.QUERY, order="dph_total", storage=50
        )
        self.sdk.create_instance.assert_called_once_with(
            4,
            image="test",
            disk=50,
            ssh=True,
            direct=True,
            label="libafl-llm",
            login=None,
        )
        self.assertEqual(self.session.load().credit, 9.95)
        self.assertEqual(
            (vast.STATE / "tree/SOURCE").read_text(), "commit abc\n M file\npatch\n"
        )
        launch = next(s for s in self.runner.scripts if "setsid" in s)
        self.assertIn("python3 scripts/start.py prepare --idle-hours 2", launch)
        self.assertIn(
            "cargo build --release --locked && python3 scripts/build_kernel.py; echo $?",
            launch,
        )
        self.assertEqual(launch.count("setsid nohup"), 2)
        rsync = next(c for c in self.runner.calls if "--delete" in c)
        self.assertIn("--exclude=/runs/", rsync)
        self.assertIn("--exclude=/target/", rsync)
        self.assertIn("ControlPersist=600", shlex.split(rsync[rsync.index("-e") + 1]))
        with self.assertRaises(vast.Failure):
            self.cli("up")
        self.sdk.create_instance.assert_called_once()

    def test_reservation(self) -> None:
        vast.STATE.mkdir(parents=True)
        with self.assertRaises(vast.Failure):
            self.cli("up")
        self.sdk.create_instance.assert_not_called()

    def test_manifest_check(self) -> None:
        os.environ["VAST_IMAGE"] = ""
        Path("scripts").mkdir()
        Path("scripts/Dockerfile").write_bytes(b"abc")
        with patch.object(vast, "urlopen") as http:
            http.side_effect = [io.BytesIO(b'{"token":"anonymous"}'), io.BytesIO()]
            self.cli("up")
        head = http.call_args.args[0]
        self.assertEqual(head.get_method(), "HEAD")
        self.assertEqual(
            head.full_url,
            "https://ghcr.io/v2/mkutay/libafl-llm-tools/manifests/ba7816bf8f01cfea",
        )
        self.assertTrue(self.session.load().image.endswith(":ba7816bf8f01cfea"))

    def test_failed_rental(self) -> None:
        self.sdk.show_instance.return_value = {
            "actual_status": "offline",
            "status_msg": "host down",
        }
        with self.assertRaisesRegex(vast.Failure, "host down"):
            self.cli("up")
        self.sdk.destroy_instance.assert_called_once_with(42)

    def test_signal_mask_covers_save(self) -> None:
        real = signal.pthread_sigmask

        def mask(how: int, signals: set) -> set:
            if how == signal.SIG_SETMASK:
                self.assertEqual(self.session.load().id, 42)
            return real(how, signals)

        def create(*args: object, **kwargs: object) -> dict:
            self.assertTrue(vast.SIGNALS <= real(signal.SIG_BLOCK, []))
            return {"new_contract": 42}

        self.sdk.create_instance.side_effect = create
        with patch.object(signal, "pthread_sigmask", mask):
            self.cli("up")

    def test_interrupt_rolls_back(self) -> None:
        self.sdk.show_instance.side_effect = KeyboardInterrupt
        with self.assertRaises(KeyboardInterrupt):
            self.cli("up")
        self.sdk.destroy_instance.assert_called_once_with(42)
        self.assertFalse(vast.STATE.exists())

    def test_ssh_timeout(self) -> None:
        self.runner.outages = 1000
        with self.assertRaisesRegex(vast.Failure, "connection refused") as caught:
            self.cli("up")
        self.assertNotIn("Welcome", str(caught.exception))
        self.assertEqual(self.elapsed, 600)
        self.sdk.destroy_instance.assert_called_once_with(42)

    def test_prepare_failure(self) -> None:
        self.runner.polls = ["failed wrong digest\nbuilt 0"]
        with self.assertRaisesRegex(vast.Failure, "wrong digest"):
            self.cli("up")
        self.sdk.destroy_instance.assert_called_once_with(42)

    def test_build_failure_keeps_instance(self) -> None:
        self.runner.polls = ["prepare pulling\nbuilt 101", "ready"]
        with self.assertRaisesRegex(vast.Failure, "sync"):
            self.cli("up")
        self.assertIn("compiler diagnostic", self.err.getvalue())
        self.sdk.destroy_instance.assert_not_called()
        self.runner.polls = ["built 0"]
        self.cli("sync")
        self.assertEqual(sum("scripts/start.py" in s for s in self.runner.scripts), 1)

    def test_refresh(self) -> None:
        self.saved()
        self.runner.outages = 1
        self.session.remote("true")
        first, second = self.runner.calls
        self.assertIn("root@old", first)
        self.assertIn("root@direct", second)
        self.assertIn("2301", second)
        self.assertIn("ServerAliveCountMax=4", second)
        socket = next(x for x in second if x.startswith("ControlPath="))
        self.assertLess(len(socket.split("=", 1)[1].replace("%C", "x" * 40)), 104)
        self.sdk.show_instance.return_value = {"ssh_host": "proxy", "ssh_port": 222}
        self.session.refresh()
        self.assertEqual(vast.ADDRESS.read_text().split(), ["proxy", "222"])

    def test_copy_retries_and_verifies(self) -> None:
        self.saved()
        self.runner.copies = [12, 10, 0, 30, 0]
        self.runner.waits = ["done 7 dir"]
        self.assertEqual(self.cli("wait", "demo"), 7)
        copies = [c for c in self.runner.calls if "-az" in c]
        self.assertEqual(len(copies), 5)
        self.assertNotIn("--ignore-missing-args", copies[2])
        self.assertEqual(
            [s for s in copies[-1] if s not in ("--dry-run", "--itemize-changes")],
            copies[2],
        )
        for ext in ("", *vast.FILES):
            self.assertIn(f"root@direct:{vast.REMOTE}/runs/demo{ext}", copies[-1])
        self.assertTrue(Path("runs/demo.copied").is_file())

    def test_unverified(self) -> None:
        self.saved()
        self.runner.changes = ">f++++++++ output"
        with self.assertRaisesRegex(vast.Failure, "incomplete"):
            self.cli("wait", "demo")
        self.assertFalse(Path("runs/demo.copied").exists())

    def test_outage_after_job_finishes(self) -> None:
        self.saved()
        self.runner.copies = [12] * 7
        self.cli("wait", "demo")
        self.assertGreater(self.elapsed, 180)
        self.assertTrue(Path("runs/demo.copied").exists())

    def test_paths_and_shell(self) -> None:
        self.saved()
        self.cli("push", "folder/sub dir")
        self.cli("pull", "data/file")
        transfers = [c for c in self.runner.calls if "-az" in c]
        self.assertEqual(
            transfers[0][-2:], ["./folder/sub dir", f"root@old:{vast.REMOTE}/folder/"]
        )
        self.assertEqual(transfers[1][-1], "data/")
        self.assertTrue(Path("data").is_dir())
        with self.assertRaises(vast.Failure):
            self.cli("pull", "../elsewhere")
        self.cli("ssh")
        self.assertIn("-t", self.runner.calls[-1])
        self.assertIn("exec bash -l", self.runner.scripts[-1])
        self.runner.outages = 1
        self.assertEqual(self.cli("ssh", "echo hello"), 255)
        self.assertNotIn("Welcome", self.err.getvalue())

    def test_ambiguous_start(self) -> None:
        self.saved()
        self.runner.lost_reply = True
        self.cli("run", "demo", "echo ok", "--detach")
        self.assertEqual(self.runner.inputs, [f"cd {vast.REMOTE}\necho ok\n"])
        self.runner.clash = True
        with self.assertRaisesRegex(vast.Failure, "exists"):
            self.cli("run", "other", "true", "--detach")

    def test_name_and_running_guards(self) -> None:
        self.saved()
        Path("runs/demo.pid").touch()
        with self.assertRaisesRegex(vast.Failure, "locally"):
            self.cli("run", "demo", "true")
        Path("runs/.jobs/live").mkdir(parents=True)
        Path("runs/live.pid").write_text("42\n")
        Path("proc/42").mkdir(parents=True)
        Path("proc/42/cmdline").write_bytes(b"bash\0-c\0bash -l runs/live.sh\0")
        with self.assertRaisesRegex(vast.Failure, "live running"):
            self.cli("run", "next", "true")
        with self.assertRaisesRegex(vast.Failure, "exists"):
            self.cli("run", "live", "true", "--concurrent")
        Path("SOURCE").touch()
        Path("runs/host.txt").touch()
        self.cli("run", "next", "true", "--concurrent", "--detach")
        self.assertEqual(Path("runs/next.sh").read_text(), f"cd {vast.REMOTE}\ntrue\n")

    def test_launch_records_pid_and_replay_keeps_first_job(self) -> None:
        self.saved()
        Path("SOURCE").touch()
        Path("runs/host.txt").touch()
        self.cli("run", "demo", "true", "--detach")
        pid = Path("runs/demo.pid").read_text()
        self.assertGreater(int(pid), 0)
        launch = self.runner.scripts[-1]
        self.assertIn("echo $$ > runs/demo.pid", launch)
        self.assertIn("&\necho $! > runs/demo.pid", launch)
        self.assertLess(launch.index("flock 9"), launch.index("/token"))
        replay = self.runner(self.runner.calls[-1], input="different")
        self.assertEqual(replay.returncode, 0, replay.stderr)
        self.assertEqual(Path("runs/demo.pid").read_text(), pid)
        self.assertEqual(Path("runs/demo.sh").read_text(), self.runner.inputs[0])
        Path("runs/.jobs/demo/token").write_text("another-token\n")
        clash = self.runner(self.runner.calls[-1], input="different")
        self.assertEqual(clash.returncode, 1)
        self.assertIn("job demo exists", clash.stderr)

    def test_job_states_and_launch_after_loss(self) -> None:
        self.saved()
        for name in ("missing", "dead", "reused", "live", "done"):
            Path(f"runs/.jobs/{name}").mkdir(parents=True)
        Path("runs/dead.pid").write_text("99")
        Path("proc/42").mkdir(parents=True)
        Path("proc/42/cmdline").write_bytes(b"bash\0-c\0bash -l runs/live.sh\0")
        Path("runs/reused.pid").write_text("42")
        Path("runs/live.pid").write_text("42")
        Path("runs/live.exit").touch()
        Path("runs/done.exit").write_text("7\n")
        self.assertEqual(
            self.session.jobs(),
            {
                "missing": "lost",
                "dead": "lost",
                "reused": "lost",
                "live": "running",
                "done": "finished",
            },
        )
        Path("runs/live.exit").write_text("0\n")
        Path("SOURCE").touch()
        Path("runs/host.txt").touch()
        self.assertEqual(self.cli("run", "next", "true", "--detach"), 0)

    def test_lost_job_wait_and_guards(self) -> None:
        self.saved()
        Path("runs/.jobs/demo").mkdir(parents=True)
        Path("runs/demo.log").write_text("interrupted\n")
        self.runner.waits = None
        self.cli("status")
        self.assertIn("demo lost", self.out.getvalue())
        self.session.guard(destroying=False)
        with self.assertRaisesRegex(vast.Failure, "demo lost.*wait demo"):
            self.session.guard(destroying=True)
        self.assertEqual(self.cli("wait", "demo"), 1)
        self.assertIn("lost before it wrote an exit status", self.err.getvalue())
        self.assertIn("partial", self.err.getvalue())
        copy, verify = [c for c in self.runner.calls if "-az" in c]
        self.assertIn("--ignore-missing-args", copy)
        self.assertIn("--dry-run", verify)
        self.assertIn("--itemize-changes", verify)
        self.assertEqual(
            [s for s in verify if s not in ("--dry-run", "--itemize-changes")], copy
        )
        for ext in ("", *vast.FILES):
            self.assertIn(f"root@old:{vast.REMOTE}/runs/demo{ext}", copy)
        self.assertTrue(Path("runs/demo.copied").is_file())
        self.session.guard(destroying=True)

    def test_lost_job_unverified(self) -> None:
        self.saved()
        Path("runs/.jobs/demo").mkdir(parents=True)
        self.runner.waits = None
        self.runner.changes = ">f++++++++ demo.log"
        with self.assertRaisesRegex(vast.Failure, "incomplete"):
            self.cli("wait", "demo")
        self.assertFalse(Path("runs/demo.copied").exists())

    def test_wait_outage(self) -> None:
        self.saved()
        self.runner.outages = 20
        self.runner.waits = ["line a", "line b", "line c", "done 0"]
        self.cli("wait", "demo")
        self.assertEqual(self.elapsed, 690)
        self.assertNotIn("line b", self.out.getvalue())
        self.runner.outages = 100
        with self.assertRaisesRegex(vast.Failure, "wait demo resumes"):
            self.cli("wait", "demo")

    def test_down_safety(self) -> None:
        self.saved()
        for state in ("running", "finished"):
            self.runner.jobs = f"{state} demo\nend"
            with self.assertRaisesRegex(vast.Failure, "wait demo"):
                self.cli("down")
        self.runner.outages = 50
        with self.assertRaisesRegex(vast.Failure, "cannot check"):
            self.cli("down")
        self.sdk.destroy_instance.assert_not_called()
        self.cli("down", "--force")
        self.sdk.destroy_instance.assert_called_once_with(42)

    def test_down_confirmation(self) -> None:
        self.saved()
        self.runner.jobs = "finished demo\nend"
        Path("runs/demo.copied").touch()
        self.sdk.show_instances.side_effect = [
            requests.HTTPError(),
            [{"id": "42"}],
            [{"id": 43}],
        ]
        self.cli("down")
        self.assertEqual(self.elapsed, 4)
        self.assertFalse(vast.STATE.exists())
        self.assertIn("-O", self.runner.calls[-1])

    def test_unconfirmed_keeps_state(self) -> None:
        self.saved()
        self.sdk.show_instances.return_value = [{"id": 42}]
        with self.assertRaisesRegex(vast.Failure, "may still bill"):
            self.cli("down")
        self.assertTrue(vast.INSTANCE.exists())

    def test_stop_start(self) -> None:
        self.saved()
        self.runner.jobs = "running demo\nend"
        with self.assertRaisesRegex(vast.Failure, "running"):
            self.cli("stop")
        self.sdk.show_instance.side_effect = (
            [self.running, {"actual_status": "stopped"}]
            + [{"actual_status": "scheduling"}] * 32
            + [self.running] * 3
        )
        self.cli("stop", "--force")
        self.sdk.stop_instance.assert_called_once_with(42)
        self.runner.polls = ["ready"]
        self.cli("start")
        self.sdk.start_instance.assert_called_once_with(42)
        self.assertIn("probably rented", self.out.getvalue())
        self.assertNotIn("cargo build", "".join(self.runner.scripts))
        self.assertIn("direct", vast.ADDRESS.read_text())

    def test_status(self) -> None:
        self.saved()
        self.runner.jobs = "running a\nfinished b\nfinished c\nend"
        Path("runs/c.copied").touch()
        self.cli("status")
        for fragment in (
            "$0.5500",
            "a running",
            "b finished",
            "c copied",
            "active: recent job",
        ):
            self.assertIn(fragment, self.out.getvalue())

    def test_validation(self) -> None:
        for name in ("", ".", "..", ".vast", "bad name", "a/b", "$x", "job\n"):
            with self.assertRaises(argparse.ArgumentTypeError):
                vast.job_name(name)
        self.assertEqual(vast.job_name("A.b-2_"), "A.b-2_")

    def test_key(self) -> None:
        self.session.check_key()
        self.runner.key_ok = False
        Path("key.pub").write_text("ssh-ed25519 ABC one")
        self.runner.agent = "ssh-rsa ABC one\nssh-ed25519 XYZ two"
        with self.assertRaisesRegex(vast.Failure, "ssh-add"):
            self.cli("up")
        self.sdk.search_offers.assert_not_called()
        self.runner.agent += "\nssh-ed25519 ABC different"
        self.session.check_key()

    def test_old_rsync(self) -> None:
        self.runner.version = "3.0.9"
        with self.assertRaisesRegex(vast.Failure, "3.1"):
            self.cli("up")
        self.sdk.create_instance.assert_not_called()

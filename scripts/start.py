"""Prepare a tools container and stop it after a period of inactivity."""

import argparse
import json
import math
import os
import signal
import subprocess
import sys
import time
from collections.abc import Callable, Generator
from contextlib import contextmanager
from pathlib import Path
from typing import Any
from urllib.error import HTTPError
from urllib.request import Request, urlopen

# Ollama reloads the model when num_ctx changes. Warm it with the CLI defaults.
DEFAULTS = json.loads((Path(__file__).resolve().parents[1] / "ollama.json").read_text())
MODEL = DEFAULTS["model"]
DIGEST = DEFAULTS["digest"]
NUM_CTX = DEFAULTS["num_ctx"]
API = "http://127.0.0.1:11434/api/"
RUNS = Path("runs")
PROC = Path("/proc")
type Clock = Callable[[], float]
type Sleep = Callable[[float], None]
type Open = Callable[..., Any]


class Failure(Exception):
    pass


def log(message: str) -> None:
    print(message, flush=True)


class Stalled(Exception):
    pass


@contextmanager
def stall_timer() -> Generator[None]:
    # Bound a blocked read even when the last line was a late heartbeat.
    def expired(signum: int, frame: object) -> None:
        raise Stalled

    old = signal.signal(signal.SIGALRM, expired)
    try:
        signal.alarm(180)
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, old)


def request(url: str, body: dict | None = None, method: str | None = None) -> Request:
    data = json.dumps(body).encode() if body is not None else None
    return Request(url, data, {"Content-Type": "application/json"}, method=method)


def detached(command: list[str], name: str, spawn: Callable = subprocess.Popen) -> None:
    with (RUNS / f"{name}.log").open("a") as output:
        proc = spawn(
            command,
            start_new_session=True,
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.STDOUT,
        )
    (RUNS / f"{name}.pid").write_text(f"{proc.pid}\n")


class Ollama:
    def __init__(
        self,
        http: Open = urlopen,
        clock: Clock = time.monotonic,
        sleep: Sleep = time.sleep,
        spawn: Callable = subprocess.Popen,
    ):
        self.http, self.clock, self.sleep, self.spawn = http, clock, sleep, spawn

    def call(self, path: str, body: dict | None = None, timeout: float = 10) -> dict:
        with self.http(request(API + path, body), timeout=timeout) as response:
            result = json.load(response)
        if "error" in result:
            raise Failure(result["error"])
        return result

    def serve(self) -> str:
        deadline = self.clock() + 120
        started = False
        while self.clock() < deadline:
            try:
                return self.call("version", timeout=2)["version"]
            except OSError:
                if not started:
                    detached(["ollama", "serve"], "ollama", self.spawn)
                    started = True
                self.sleep(1)
        raise Failure("ollama serve did not start, see runs/ollama.log")

    def model(self, endpoint: str) -> dict:
        return next(
            (
                m
                for m in self.call(endpoint)["models"]
                if MODEL in (m.get("model"), m.get("name"))
            ),
            {},
        )

    def download(self) -> None:
        # A read timeout alone misses a server that repeats the same progress.
        progress = self.clock()
        seen: dict[str, int] = {}
        reports: dict[str, tuple[float, int]] = {}
        req = request(API + "pull", {"model": MODEL, "stream": True})
        with stall_timer(), self.http(req, timeout=190) as stream:
            for line in stream:
                now = self.clock()
                if now - progress >= 180:
                    raise Stalled
                row = json.loads(line)
                if "error" in row:
                    raise Failure(row["error"])
                if row.get("status") == "success":
                    return
                total, done = row.get("total"), row.get("completed", 0)
                if not total or "digest" not in row:
                    continue
                layer = row["digest"]
                if done > seen.get(layer, 0):
                    progress = now
                    signal.alarm(180)
                    seen[layer] = done
                last, count = reports.get(layer, (now, 0))
                if count == total:
                    continue
                if layer not in reports or now - last >= 30 or done == total:
                    rate = (done - count) / (now - last) if now > last else 0
                    log(
                        f"{layer.removeprefix('sha256:')[:12]} {done / 1e6:.1f}/{total / 1e6:.1f} MB "
                        f"{100 * done / total:.1f}% {rate / 1e6:.2f} MB/s"
                    )
                    reports[layer] = now, done
        raise Stalled("pull ended before success")

    def ensure_model(self) -> None:
        if self.model("tags").get("digest") == DIGEST:
            log(f"{MODEL} already on disk")
            return
        for attempt in range(6):
            try:
                self.download()
                break
            except (Stalled, TimeoutError) as error:
                reason = str(error) or "pull stalled for 180 s"
                if attempt == 5:
                    raise Failure(f"model {reason} after five retries") from None
                log(f"{reason}, resuming ({attempt + 1}/5)")
        got = self.model("tags").get("digest")
        if got != DIGEST:
            raise Failure(f"model digest {got}, expected {DIGEST}")

    def warm(self) -> str:
        log(f"loading {MODEL}")
        before = self.clock()
        response = self.call(
            "generate",
            {
                "model": MODEL,
                "prompt": "",
                "keep_alive": -1,
                "stream": False,
                "options": {"num_ctx": NUM_CTX},
            },
            timeout=900,
        )
        seconds = (
            response["load_duration"] / 1e9
            if "load_duration" in response
            else self.clock() - before
        )
        model = self.model("ps")
        if not model.get("size"):
            raise Failure(f"{MODEL} is missing from Ollama's loaded models")
        result = f"load {seconds:.2f} s, {100 * model['size_vram'] / model['size']:.1f}% in GPU memory"
        log(result)
        return result


def host(image: str, version: str, load: str, runner: Callable = subprocess.run) -> str:
    def output(*argv: str) -> str:
        return runner(
            list(argv), text=True, capture_output=True, check=True
        ).stdout.strip()

    cpu = next(
        (
            line.split(":", 1)[1].strip()
            for line in (PROC / "cpuinfo").read_text().splitlines()
            if line.startswith("model name")
        ),
        "unknown",
    )
    quota = Path("/sys/fs/cgroup/cpu.max")
    limit = quota.read_text().strip() if quota.exists() else "unknown"
    memory = int((PROC / "meminfo").read_text().split()[1]) / 1024**2
    gpu = output(
        "nvidia-smi",
        "--query-gpu=name,driver_version,memory.total",
        "--format=csv,noheader",
    )
    env = " ".join(
        f"{k}={os.environ[k]}"
        for k in sorted(os.environ)
        if k.startswith(("OLLAMA_", "LLAMA_ARG_"))
        and not any(s in k for s in ("KEY", "TOKEN", "PASSWORD", "SECRET"))
    )
    return (
        f"image: {image}\ncpu: {cpu}, {output('nproc')} threads, quota {limit}\n"
        f"memory: {memory:.1f} GiB\ngpu: {gpu}\n"
        f"lean: {output(os.environ['LIBAFL_LLM_LEAN'] + '/bin/lean', '--version')}\n"
        f"rust: {output('rustc', '--version')}\nollama: {version} {env}\n"
        f"model: {MODEL} {DIGEST}, {load}\n"
    )


def cmdline(pid: str) -> bytes:
    try:
        if pid.isdecimal():
            return (PROC / pid / "cmdline").read_bytes()
    except OSError:
        pass
    return b""


def process(path: Path) -> bytes:
    try:
        return cmdline(path.read_text().strip())
    except OSError:
        return b""


def activity(cutoff: float) -> str | None:
    for path in RUNS.glob("*.pid"):
        if f"runs/{path.stem}.sh".encode() in process(path):
            try:
                if path.with_suffix(".exit").stat().st_size:
                    continue
            except FileNotFoundError:
                pass
            return f"job {path.stem}"
    if any(b"@pts/" in cmdline(p.name) for p in PROC.iterdir() if p.name.isdecimal()):
        return "interactive SSH"
    for path in (RUNS / ".active", RUNS / "start.done", *RUNS.glob("*.exit")):
        try:
            if path.stat().st_mtime >= cutoff:
                return f"recent {path}"
        except FileNotFoundError:
            continue
    return None


def credentials() -> tuple[str, str]:
    names = ("CONTAINER_ID", "CONTAINER_API_KEY")
    values = {k: os.getenv(k, "") for k in names}
    if not all(values.values()):
        try:
            for entry in (PROC / "1/environ").read_bytes().split(b"\0"):
                key, _, value = entry.partition(b"=")
                name = os.fsdecode(key)
                if name in values and not values[name]:
                    values[name] = os.fsdecode(value)
        except OSError:
            pass
    return values[names[0]], values[names[1]]


def watch(
    hours: float,
    http: Open = urlopen,
    clock: Clock = time.time,
    sleep: Sleep = time.sleep,
) -> None:
    ident, key = credentials()
    if not hours or not ident.isdecimal() or not key:
        log("idle stop disabled (zero hours or missing container credentials)")
        return
    req = request(
        f"https://console.vast.ai/api/v0/instances/{ident}/",
        {"state": "stopped"},
        "PUT",
    )
    req.add_header("Authorization", "Bearer " + key)
    while True:
        reason = activity(clock() - 3600 * hours)
        if reason:
            log(f"active: {reason}")
        else:
            log(f"idle for {hours:g} hours, requesting stop")
            try:
                with http(req, timeout=30) as response:
                    log(f"stop HTTP {response.status}")
                    if 200 <= response.status < 300:
                        return
            except HTTPError as error:
                log(f"stop HTTP {error.code}")
            except OSError:
                log("stop request failed")
        sleep(300)


def prepare(
    image: str, hours: float, ollama: Ollama, runner: Callable = subprocess.run
) -> None:
    RUNS.mkdir(exist_ok=True)
    done, failed = RUNS / "start.done", RUNS / "start.failed"
    try:
        done.unlink(missing_ok=True)
        failed.unlink(missing_ok=True)
        version = ollama.serve()
        ollama.ensure_model()
        load = ollama.warm()
        (RUNS / "host.txt").write_text(host(image, version, load, runner))
        if hours and b"watch" not in process(RUNS / "watchdog.pid").split(b"\0"):
            (RUNS / ".active").touch()
            detached(
                ["python3", "scripts/start.py", "watch", "--idle-hours", str(hours)],
                "watchdog",
                ollama.spawn,
            )
        done.touch()
    except (Exception, KeyboardInterrupt) as error:
        reason = str(error) or type(error).__name__
        failed.write_text(reason + "\n")
        raise Failure(reason) from error


def main() -> int:
    parser = argparse.ArgumentParser()
    subs = parser.add_subparsers(dest="command", required=True)
    setup = subs.add_parser("prepare")
    setup.add_argument("--image", default="unknown")
    setup.add_argument("--idle-hours", type=float, default=3)
    subs.add_parser("watch").add_argument("--idle-hours", type=float, required=True)
    args = parser.parse_args()
    if args.idle_hours < 0 or not math.isfinite(args.idle_hours):
        parser.error("idle hours must be finite and nonnegative")
    try:
        if args.command == "watch":
            watch(args.idle_hours)
        else:
            prepare(args.image, args.idle_hours, Ollama())
    except (Failure, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

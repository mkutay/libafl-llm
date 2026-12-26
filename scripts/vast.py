#!/usr/bin/env -S uv run --project scripts --locked --quiet

"""Manage one Vast.ai development instance from the repository root."""

import argparse
import hashlib
import json
import math
import os
import re
import secrets
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Generator
from contextlib import contextmanager, suppress
from dataclasses import asdict, dataclass
from datetime import UTC, datetime, timedelta
from pathlib import Path
from shlex import quote
from typing import Any
from urllib.error import URLError
from urllib.request import Request, urlopen

import requests
from vastai.sdk import VastAI

RUNS = Path("runs")
STATE = RUNS / ".vast"
INSTANCE = STATE / "instance.json"
ADDRESS = STATE / "address"
REMOTE = "/opt/libafl-llm"
CONSOLE = "https://cloud.vast.ai/instances/"
QUERY = (
    "gpu_name=RTX_4090 num_gpus=1 verified=true rentable=true direct_port_count>=1 "
    "reliability>0.98 cuda_vers>=12.4 cpu_cores_effective>=16 cpu_ram>=32 "
    "disk_space>=50 inet_down>=500 geolocation notin [CN]"
)
SIGNALS = {signal.SIGINT, signal.SIGTERM, signal.SIGHUP}
RETRIES = (10, 20, 40, 60)
FILES = (".log", ".exit", ".sh", ".pid", ".source", ".host.txt")
ACTIVE = "mkdir -p runs && touch runs/.active"
# The instrumented kernel needs the same Lean toolchain as the code that uses it.
BUILD = "cargo build --release --locked && python3 scripts/build_kernel.py"
JOB_STATE = """job_state() {
    local base="runs/$1" pid
    if [[ ! -s "$base.exit" ]] && pid=$(cat "$base.pid" 2>/dev/null) &&
        [[ $pid =~ ^[1-9][0-9]*$ ]] && grep -aFq "$base.sh" "/proc/$pid/cmdline" 2>/dev/null; then
        echo running
    elif [[ -s "$base.exit" ]]; then
        echo finished
    else
        echo lost
    fi
}"""
# Wait for any in-flight launch to publish its token and PID before reading.
JOB_READ_LOCK = """set -e
exec 9>runs/.jobs.lock
flock -s 9
"""
type Row = dict[str, Any]
type Result = subprocess.CompletedProcess[str]


class Failure(Exception):
    pass


class Unreachable(Failure):
    pass


@dataclass
class Rental:
    id: int
    offer: Row
    image: str
    created: float
    idle_hours: float
    credit: float


def published(image: str) -> bool:
    repo, _, tag = image.removeprefix("ghcr.io/").rpartition(":")
    try:
        with urlopen(
            f"https://ghcr.io/token?scope=repository:{repo}:pull", timeout=20
        ) as response:
            token = json.load(response)["token"]
        req = Request(
            f"https://ghcr.io/v2/{repo}/manifests/{tag}",
            method="HEAD",
            headers={
                "Authorization": f"Bearer {token}",
                "Accept": "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json",
            },
        )
        with urlopen(req, timeout=20):
            return True
    except (URLError, TimeoutError, KeyError, ValueError):
        return False


def prices(row: Row) -> str:
    def cost(field: str) -> str:
        value = row.get(field)
        return "?" if value is None else f"${float(value):.4f}"

    return (
        f"{row.get('gpu_name')} in {row.get('geolocation')}, {row.get('cpu_name')} "
        f"({row.get('cpu_cores_effective')} cores), {cost('dph_total')}/h "
        f"including storage {cost('storage_total_cost')}/h, "
        f"download {cost('inet_down_cost')}/GB, upload {cost('inet_up_cost')}/GB"
    )


def job_name(name: str) -> str:
    if name in {".", "..", ".vast"} or not re.fullmatch(r"[A-Za-z0-9._-]+", name):
        raise argparse.ArgumentTypeError("invalid job name")
    return name


def login(script: str) -> str:
    body = f"{ACTIVE} || exit 1\n{script}"
    return f"cd {REMOTE} && bash -lc {quote(body)}"


def without_banner(stderr: str) -> str:
    return "\n".join(
        line
        for line in stderr.splitlines()
        if not line.startswith(("Welcome to vast.ai", "Have fun!"))
    ).strip()


def check(result: Result) -> str:
    if result.returncode:
        error = without_banner(result.stderr)
        kind = (
            Unreachable
            if result.returncode == 255
            or (result.args[0] == "rsync" and result.returncode in {10, 12, 30, 35})
            else Failure
        )
        raise kind(f"{result.args[0]} exited {result.returncode}: {error.strip()}")
    return result.stdout


@contextmanager
def blocked() -> Generator[None]:
    old = signal.pthread_sigmask(signal.SIG_BLOCK, SIGNALS)
    try:
        yield
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, old)


class Session:
    def __init__(
        self,
        sdk: VastAI,
        runner: Callable[..., Result] = subprocess.run,
        sleep: Callable[[float], None] = time.sleep,
        clock: Callable[[], float] = time.monotonic,
        now: Callable[[], float] = time.time,
    ):
        self.sdk, self.runner = sdk, runner
        self.sleep, self.clock, self.now = sleep, clock, now
        self.key = Path(os.getenv("VAST_KEY", "~/.ssh/id_ed25519")).expanduser()
        self.rsync_checked = False
        self.prepared = False

    def load(self) -> Rental:
        if not INSTANCE.is_file():
            raise Failure("no instance, run scripts/vast.py up")
        rental = Rental(**json.loads(INSTANCE.read_text()))
        if type(rental.id) is not int or rental.id <= 0:
            raise Failure(f"invalid instance ID, check {CONSOLE}")
        return rental

    def execute(self, args: list[str], data: str | None = None) -> Result:
        return self.runner(
            args, input=data, text=True, capture_output=True, errors="surrogateescape"
        )

    def check_key(self) -> None:
        key = str(self.key)
        if not self.execute(["ssh-keygen", "-y", "-P", "", "-f", key]).returncode:
            return
        pub = Path(key + ".pub")
        if pub.is_file():
            fields = pub.read_text().split()[:2]
            keys = self.execute(["ssh-add", "-L"])
            if (
                not keys.returncode
                and len(fields) == 2
                and any(line.split()[:2] == fields for line in keys.stdout.splitlines())
            ):
                return
        add = "ssh-add --apple-use-keychain" if sys.platform == "darwin" else "ssh-add"
        raise Failure(
            f"cannot use {key} without a prompt. Run {add} {quote(key)} with {pub} alongside the key, or set VAST_KEY to a key without a passphrase"
        )

    def check_rsync(self) -> None:
        if self.rsync_checked:
            return
        try:
            version = check(self.execute(["rsync", "--version"]))
        except FileNotFoundError:
            version = ""
        match = re.search(r"version\s+(\d+)\.(\d+)", version)
        if not match or tuple(map(int, match.groups())) < (3, 1):
            raise Failure("install rsync 3.1 or later")
        self.rsync_checked = True

    def instance(self) -> Row:
        ident = self.load().id
        row = self.sdk.show_instance(ident)
        if not row:
            raise Failure(f"instance {ident} not found, check {CONSOLE}")
        return row

    def refresh(self) -> None:
        try:
            row = self.instance()
        except requests.RequestException:
            raise Unreachable("cannot refresh SSH address") from None
        mapping = (row.get("ports") or {}).get("22/tcp")
        host, port = row.get("ssh_host"), row.get("ssh_port")
        if mapping and row.get("public_ipaddr") and mapping[0].get("HostPort"):
            host, port = row["public_ipaddr"], mapping[0]["HostPort"]
        if not host or not port:
            raise Unreachable("instance has no SSH address yet")
        ADDRESS.write_text(f"{host.strip()} {int(port)}\n")

    def connection(self) -> tuple[list[str], str]:
        if not ADDRESS.exists():
            self.refresh()
        host, port = ADDRESS.read_text().split()
        socket = Path(tempfile.gettempdir()) / "v-%C"
        # OpenSSH appends ".<16 random characters>" while binding the master.
        if len(os.fsencode(socket)) - 2 + 40 + 17 >= 104:
            socket = Path(f"/tmp/v-{os.getuid()}-%C")
        ssh = ["ssh", "-i", str(self.key), "-p", port]
        for option in (
            "BatchMode=yes",
            "IdentitiesOnly=yes",
            f"UserKnownHostsFile={STATE}/known_hosts",
            "StrictHostKeyChecking=accept-new",
            "ServerAliveInterval=30",
            "ServerAliveCountMax=4",
            "ConnectTimeout=20",
            "ControlMaster=auto",
            "ControlPersist=600",
            f"ControlPath={socket}",
        ):
            ssh.extend(["-o", option])
        return ssh, f"root@{host}"

    def transport(
        self,
        command: Callable[[list[str], str], list[str]],
        data: str | None = None,
        retry: bool = True,
    ) -> str:
        for attempt, delay in enumerate((*RETRIES, 0)):
            try:
                return check(self.execute(command(*self.connection()), data))
            except Unreachable:
                if attempt == 0:
                    with suppress(Unreachable):
                        self.refresh()
                if not retry or not delay:
                    raise
                self.sleep(delay)
        raise AssertionError

    def remote(self, script: str, data: str | None = None, retry: bool = True) -> str:
        return self.transport(
            lambda ssh, dest: [*ssh, dest, login(script)], data, retry
        )

    def shell(self, args: list[str]) -> int:
        ssh, dest = self.connection()
        script = " ".join(args) if args else "exec bash -l"
        command = login(script)
        result = self.runner(
            [*ssh, *([] if args else ["-t"]), dest, command],
            text=True,
            stderr=subprocess.PIPE,
        )
        if result.returncode == 255:
            with suppress(Unreachable):
                self.refresh()
        if message := without_banner(result.stderr):
            print(message, file=sys.stderr)
        return result.returncode

    def rsync(
        self,
        sources: list[str],
        target: str,
        *,
        push: bool = False,
        options: tuple[str, ...] = (),
    ) -> str:
        self.check_rsync()

        def command(ssh: list[str], dest: str) -> list[str]:
            prefix = f"{dest}:{REMOTE}/"
            paths = (
                [*sources, prefix + target]
                if push
                else [*(prefix + p for p in sources), target]
            )
            return [
                "rsync",
                "-az",
                *options,
                "-s",
                "-e",
                shlex.join(ssh),
                f"--rsync-path=cd {REMOTE} && {ACTIVE} && exec rsync",
                "--",
                *paths,
            ]

        return self.transport(command)

    def copy(self, paths: list[Path], push: bool) -> None:
        for path in paths:
            if (
                path.is_absolute()
                or ".." in path.parts
                or not path.parts
                or not path.resolve().is_relative_to(Path.cwd())
                or path.is_relative_to(STATE)
            ):
                raise Failure(f"expected a working tree path, got {path}")
            if push:
                self.remote(f"mkdir -p -- {quote(str(path.parent))}")
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
            self.rsync(["./" + str(path)], str(path.parent) + "/", push=push)

    def send(self) -> None:
        self.check_rsync()
        tree = STATE / "tree"
        if tree.exists():
            shutil.rmtree(tree)
        tree.mkdir()

        def git(*args: str) -> str:
            return check(self.execute(["git", *args]))

        files = git("ls-files", "-z", "-co", "--exclude-standard")
        check(
            self.execute(
                [
                    "rsync",
                    "-a",
                    "--from0",
                    "--files-from=-",
                    "--ignore-missing-args",
                    "./",
                    f"{tree}/",
                ],
                files,
            )
        )
        source = (
            "commit "
            + git("rev-parse", "HEAD")
            + git("status", "--short")
            + git("diff", "HEAD")
        )
        (tree / "SOURCE").unlink(missing_ok=True)
        (tree / "SOURCE").write_text(source, errors="surrogateescape")
        self.rsync(
            [f"{tree}/"],
            "",
            push=True,
            options=("--delete", "--exclude=/runs/", "--exclude=/target/"),
        )

    def wait_state(self, goal: str, minutes: int, resume: bool = False) -> Row:
        deadline = self.clock() + minutes * 60
        scheduling = None
        warned = False
        while True:
            row = self.instance()
            status = row.get("actual_status")
            if status == goal or (goal == "stopped" and status == "exited"):
                return row
            if status in {"offline", "unknown", "exited"} and not (
                resume and status == "exited"
            ):
                raise Failure(f"instance {status}: {row.get('status_msg')}")
            if resume and status == "scheduling":
                if scheduling is None:
                    scheduling = self.clock()
                if not warned and self.clock() - scheduling >= 300:
                    print("GPU probably rented by someone else. down frees the disk.")
                    warned = True
            else:
                scheduling = None
            if self.clock() >= deadline:
                raise Failure(
                    f"timed out waiting for {goal} ({status}): {row.get('status_msg')}"
                )
            self.sleep(10)

    def wait_ssh(self) -> None:
        ADDRESS.unlink(missing_ok=True)
        deadline = self.clock() + 600
        while True:
            try:
                self.remote("touch /root/.no_auto_tmux", retry=False)
                return
            except Unreachable as error:
                if self.clock() >= deadline:
                    raise Failure(f"SSH login failed: {error}") from error
                self.sleep(10)

    def launch(self, rental: Rental, prepare: bool, build: bool) -> None:
        token = secrets.token_hex(16)
        # A lost reply must not restart a pull or clear an already finished build.
        lines = [
            "set -e",
            "exec 9>runs/.launch.lock",
            "flock 9",
            f'test "$(cat runs/.launch 2>/dev/null)" != {token} || exit 0',
        ]
        if prepare:
            setup = shlex.join(
                [
                    "python3",
                    "scripts/start.py",
                    "prepare",
                    "--idle-hours",
                    str(rental.idle_hours),
                    "--image",
                    rental.image,
                ]
            )
            lines.extend(
                [
                    "rm -f runs/start.done runs/start.failed",
                    f"setsid nohup {setup} >runs/start.log 2>&1 </dev/null 9>&- &",
                ]
            )
        if build:
            lines.extend(
                [
                    "rm -f runs/build.exit",
                    f"setsid nohup bash -c '{BUILD}; echo $? > runs/build.exit' >runs/build.log 2>&1 </dev/null 9>&- &",
                ]
            )
        lines.append(f"echo {token} > runs/.launch")
        self.remote("\n".join(lines))

    def steps(self, rental: Rental, *, prepare: bool, build: bool) -> None:
        self.prepared = False
        self.launch(rental, prepare, build)
        started = self.clock()
        last: dict[str, str] = {}
        build_error = ""
        while prepare or build:
            query = []
            if prepare:
                query.append(
                    'if test -f runs/start.failed; then echo "failed $(cat runs/start.failed)"; elif test -f runs/start.done; then echo ready; else echo "prepare $(tail -n 1 runs/start.log)"; fi'
                )
            if build:
                query.append(
                    'if test -s runs/build.exit; then echo "built $(cat runs/build.exit)"; else echo "build $(tail -n 1 runs/build.log)"; fi'
                )
            for line in self.remote("\n".join(query)).splitlines():
                key, _, value = line.partition(" ")
                if key == "failed":
                    raise Failure(f"prepare failed: {value}")
                if key == "ready":
                    self.prepared = True
                    prepare = False
                if key == "built":
                    build = False
                    if value != "0":
                        build_error = f"build exited {value}"
                if key in {"prepare", "build"} and value and last.get(key) != value:
                    print(line, flush=True)
                    last[key] = value
            elapsed = self.clock() - started
            if prepare and elapsed >= 3600:
                raise Failure("prepare timed out after 60 minutes")
            if build and elapsed >= 1800:
                build = False
                build_error = "build timed out after 30 minutes"
            if prepare or build:
                self.sleep(30)
        if build_error:
            try:
                print(self.remote("tail -n 30 runs/build.log"), file=sys.stderr)
            except Failure as error:
                print(error, file=sys.stderr)
            raise Failure(
                f"{build_error}. Instance kept. Fix the code and run sync, or run down"
            )
        if self.prepared:
            print(self.remote("cat runs/host.txt").rstrip())
            print(
                prices(
                    rental.offer
                    | {k: v for k, v in self.instance().items() if v is not None}
                )
            )
            print(f"Instance {rental.id} bills until stop or down.")

    def up(self, hours: float) -> None:
        if INSTANCE.exists():
            raise Failure("instance exists, use status or down")
        if not math.isfinite(hours) or hours < 0:
            raise Failure("idle hours must be finite and nonnegative")
        self.check_key()
        self.check_rsync()
        image = os.getenv("VAST_IMAGE")
        if not image:
            tag = hashlib.sha256(Path("scripts/Dockerfile").read_bytes()).hexdigest()[
                :16
            ]
            image = "ghcr.io/mkutay/libafl-llm-tools:" + tag
        login = os.getenv("VAST_LOGIN") or None
        if not login and image.startswith("ghcr.io/") and not published(image):
            raise Failure(
                f"{image} is not public. Wait for the workflow, make the package public or set VAST_LOGIN"
            )
        disk = float(os.getenv("VAST_DISK", "50"))
        query = os.getenv("VAST_QUERY", QUERY)
        offers = self.sdk.search_offers(query, order="dph_total", storage=disk)
        if not offers:
            raise Failure(f"no matching offer for {query}")
        offer = min(offers, key=lambda o: float(o["dph_total"]))
        print(f"Offer {offer['id']} {prices(offer)}", flush=True)
        credit = float(self.sdk.show_user()["credit"])
        try:
            STATE.mkdir(parents=True, mode=0o700)
        except FileExistsError:
            raise Failure(f"check {STATE} and {CONSOLE} before retrying") from None
        ident = 0
        self.prepared = False
        try:
            with blocked():
                result = self.sdk.create_instance(
                    int(offer["id"]),
                    image=image,
                    disk=disk,
                    ssh=True,
                    direct=True,
                    label="libafl-llm",
                    login=login,
                )
                if not re.fullmatch("[1-9][0-9]*", str(result.get("new_contract"))):
                    raise Failure("creation returned no instance ID")
                ident = int(result["new_contract"])
                rental = Rental(ident, offer, image, self.now(), hours, credit)
                INSTANCE.write_text(json.dumps(asdict(rental)) + "\n")
            print(f"Waiting for instance {ident} to run", flush=True)
            self.wait_state("running", 40)
            self.wait_ssh()
            self.send()
            self.steps(rental, prepare=True, build=True)
        except BaseException:
            if not self.prepared:
                with blocked():
                    if ident:
                        print(
                            f"Startup failed, destroying instance {ident}",
                            file=sys.stderr,
                        )
                        self.destroy(ident)
                    else:
                        print(
                            f"No instance ID saved, check {CONSOLE} for a possible rental",
                            file=sys.stderr,
                        )
                        STATE.rmdir()
            raise

    def destroy(self, ident: int) -> None:
        with suppress(requests.RequestException):
            self.sdk.destroy_instance(ident)
        deadline = self.clock() + 60
        while True:
            try:
                rows = self.sdk.show_instances()
                if isinstance(rows, list) and all(
                    str(row["id"]).isdecimal() and int(row["id"]) != ident
                    for row in rows
                ):
                    break
            except (requests.RequestException, KeyError, TypeError, ValueError):
                pass
            if self.clock() >= deadline:
                raise Failure(f"instance {ident} may still bill, check {CONSOLE}")
            self.sleep(2)
        if ADDRESS.exists():
            with suppress(OSError, ValueError):
                ssh, dest = self.connection()
                self.execute([*ssh, "-O", "exit", dest])
        shutil.rmtree(STATE)
        print(f"Instance {ident} destroyed")

    def jobs(self) -> dict[str, str]:
        report = self.remote(
            JOB_READ_LOCK
            + JOB_STATE
            + """
shopt -s nullglob dotglob
for job in runs/.jobs/*; do
    name=${job##*/}
    echo "$(job_state "$name") $name"
done
echo end"""
        )
        lines = report.splitlines()
        if not lines or lines[-1] != "end":
            raise Failure("incomplete job list")
        jobs = {}
        for line in lines[:-1]:
            state, _, name = line.partition(" ")
            if state not in {"running", "finished", "lost"}:
                raise Failure("invalid job list")
            try:
                job_name(name)
            except argparse.ArgumentTypeError as error:
                raise Failure("invalid remote job name") from error
            if state != "running" and (RUNS / f"{name}.copied").is_file():
                state = "copied"
            jobs[name] = state
        return jobs

    def guard(self, destroying: bool) -> None:
        try:
            jobs = self.jobs()
        except (Failure, OSError) as error:
            raise Failure(
                f"cannot check jobs over SSH, refusing to proceed: {error}"
            ) from error
        problems = [
            f"{name} {state} (wait {name} copies results)"
            for name, state in jobs.items()
            if state == "running" or (destroying and state != "copied")
        ]
        if problems:
            raise Failure("refusing: " + ", ".join(problems))

    def status(self, rental: Rental) -> None:
        row = self.instance()
        elapsed = timedelta(
            seconds=int(self.now() - (row.get("start_date") or rental.created))
        )
        spent = rental.credit - float(self.sdk.show_user()["credit"])
        print(f"Instance {rental.id} {row['actual_status']}, started {elapsed} ago")
        print(prices(rental.offer | {k: v for k, v in row.items() if v is not None}))
        print(f"Account credit spent since up (including bandwidth) ${spent:.4f}")
        if row["actual_status"] == "running":
            try:
                for name, state in self.jobs().items():
                    print(f"{name} {state}")
                print(
                    self.remote(
                        "if test -f runs/watchdog.log; then tail -n 1 runs/watchdog.log; fi"
                    ).rstrip()
                )
            except Failure as error:
                print(f"SSH unavailable: {error}", file=sys.stderr)

    def stop(self, rental: Rental, force: bool) -> None:
        if not force:
            self.guard(False)
        self.sdk.stop_instance(rental.id)
        self.wait_state("stopped", 10)
        print(
            "Stopped. Storage still bills. start resumes only if this machine's GPU is free. down destroys the instance."
        )

    def start(self, rental: Rental) -> None:
        self.sdk.start_instance(rental.id)
        self.wait_state("running", 30, resume=True)
        self.wait_ssh()
        self.steps(rental, prepare=True, build=False)

    def run(self, name: str, command: str, detach: bool, concurrent: bool) -> int:
        paths = [RUNS / (name + suffix) for suffix in ("", *FILES, ".copied")]
        if any(p.exists() or p.is_symlink() for p in [*paths, RUNS / ".jobs" / name]):
            raise Failure(f"job {name} exists locally")
        token = secrets.token_hex(16)
        job = f"runs/.jobs/{name}"
        base = f"runs/{name}"
        guard = (
            ""
            if concurrent
            else JOB_STATE
            + """
shopt -s nullglob dotglob
for other in runs/.jobs/*; do
    if [[ $(job_state "${other##*/}") == running ]]; then
        echo "job ${other##*/} running, use --concurrent" >&2
        exit 1
    fi
done"""
        )
        # Serialize the running-job check with reservation, including concurrent clients.
        launch = f"""set -e
script=$(cat)
mkdir -p runs/.jobs
exec 9>runs/.jobs.lock
flock 9
test "$(cat {job}/token 2>/dev/null)" != {token} || exit 0
for file in {shlex.join(map(str, paths))} {job}; do
    if test -e "$file" || test -L "$file"; then echo "job {name} exists" >&2; exit 1; fi
done
{guard}
mkdir {job}
echo {token} > {job}/token
printf '%s\\n' "$script" > {base}.sh
cp SOURCE {base}.source
cp runs/host.txt {base}.host.txt
setsid nohup bash -c 'echo $$ > {base}.pid; bash -l {base}.sh > {base}.log 2>&1; echo $? > {base}.exit' </dev/null >/dev/null 2>&1 9>&- &
echo $! > {base}.pid"""
        for delay in (*RETRIES, 0):
            try:
                self.remote(launch, f"cd {REMOTE}\n{command}\n", retry=False)
                break
            except Unreachable:
                found = self.remote(
                    JOB_READ_LOCK + f"if test -d {job}; then cat {job}/token; fi"
                ).strip()
                if found == token:
                    break
                if found:
                    raise Failure(f"job {name} exists") from None
                if not delay:
                    raise
                self.sleep(delay)
        print(f"{name} started. Resume with wait {name}", flush=True)
        return 0 if detach else self.wait(name)

    def collect(self, name: str, directory: bool, *, lost: bool = False) -> None:
        marker = RUNS / f"{name}.copied"
        marker.unlink(missing_ok=True)
        paths = [f"runs/{name}{ext}" for ext in FILES]
        if directory:
            paths.append(f"runs/{name}")
        options = ("--ignore-missing-args",) if lost else ()
        self.rsync(paths, "runs/", options=options)
        changes = self.rsync(
            paths, "runs/", options=(*options, "--dry-run", "--itemize-changes")
        )
        if changes:
            raise Failure(f"copy incomplete, retry wait {name}: {changes.strip()}")
        marker.write_text(datetime.fromtimestamp(self.now(), UTC).isoformat() + "\n")

    def wait(self, name: str) -> int:
        base = f"runs/{name}"
        query = f"""{JOB_READ_LOCK}{JOB_STATE}
test -d runs/.jobs/{name} || {{ echo 'unknown job {name}' >&2; exit 1; }}
case $(job_state {name}) in
    finished) echo "done $(cat {base}.exit) $(test -d {base} && echo dir)" ;;
    lost) echo lost ;;
    running) if test -f {base}.log; then echo "log $(tail -n 1 {base}.log)"; fi ;;
esac"""
        last, printed = "", -math.inf
        outage = None
        done = None
        while True:
            try:
                if done is None:
                    output = self.remote(query, retry=False).strip()
                    done = re.fullmatch(r"done (\d+)( dir)?|lost", output)
                if done:
                    if done[0] == "lost":
                        self.collect(name, directory=True, lost=True)
                        print(
                            f"{name} was lost before it wrote an exit status. "
                            "The outputs copied to runs/ are partial.",
                            file=sys.stderr,
                        )
                        return 1
                    status = int(done[1])
                    self.collect(name, bool(done[2]))
                    print(f"{name} exited {status}, copied to runs/")
                    return status
                outage = None
            except Unreachable as error:
                if outage is None:
                    outage = self.clock()
                if self.clock() - outage >= 1800:
                    raise Failure(
                        f"SSH unavailable for 30 minutes. wait {name} resumes: {error}"
                    ) from error
            else:
                output = output.removeprefix("log ")
                if output and output != last and self.clock() - printed >= 60:
                    print(output, flush=True)
                    last, printed = output, self.clock()
            self.sleep(30)

    def dispatch(self, args: argparse.Namespace) -> int:
        if args.action == "up":
            self.up(args.idle_hours)
            return 0
        rental = self.load()
        match args.action:
            case "sync":
                self.send()
                self.steps(rental, prepare=False, build=True)
            case "run":
                return self.run(args.name, args.command, args.detach, args.concurrent)
            case "wait":
                return self.wait(args.name)
            case "status":
                self.status(rental)
            case "stop":
                self.stop(rental, args.force)
            case "start":
                self.start(rental)
            case "down":
                if not args.force:
                    self.guard(True)
                self.destroy(rental.id)
            case "ssh":
                return self.shell(args.command)
            case "push" | "pull":
                self.copy(args.paths, args.action == "push")
        return 0


def parser() -> argparse.ArgumentParser:
    cli = argparse.ArgumentParser(description=__doc__)
    subs = cli.add_subparsers(dest="action", required=True)
    subs.add_parser("up").add_argument("--idle-hours", type=float, default=3)
    for action in ("sync", "status", "start"):
        subs.add_parser(action)
    for action in ("down", "stop"):
        subs.add_parser(action).add_argument("--force", action="store_true")
    run = subs.add_parser("run")
    run.add_argument("name", type=job_name)
    run.add_argument("command")
    run.add_argument("--detach", action="store_true")
    run.add_argument("--concurrent", action="store_true")
    subs.add_parser("wait").add_argument("name", type=job_name)
    subs.add_parser("ssh").add_argument("command", nargs=argparse.REMAINDER)
    for action in ("push", "pull"):
        subs.add_parser(action).add_argument("paths", type=Path, nargs="+")
    return cli


def interrupt(signum: int, frame: object) -> None:
    raise KeyboardInterrupt


def main() -> int:
    args = parser().parse_args()
    os.chdir(Path(__file__).resolve().parents[1])
    for sig in SIGNALS:
        signal.signal(sig, interrupt)
    try:
        return Session(VastAI(quiet=True)).dispatch(args)
    except KeyboardInterrupt:
        print("error: interrupted", file=sys.stderr)
    except requests.RequestException as error:
        status = (
            error.response.status_code if error.response is not None else "unavailable"
        )
        print(f"error: Vast API request failed ({status})", file=sys.stderr)
    except (Failure, OSError, RuntimeError, ValueError, KeyError) as error:
        print(f"error: {error}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())

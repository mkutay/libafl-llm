"""Build the official checker of a Lean toolchain three times, with coverage of
its kernel, with the kernel's assertions on and with sanitizers, and sokonanoda,
an independent checker that accepts every axiom.

Only the kernel's C++ is compiled, from the sources at the toolchain's commit. The
rest of `leanchecker` is linked from the libraries that come with the toolchain.
Cargo builds sokonanoda at a pinned revision."""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

LEAN = "https://github.com/leanprover/lean4"
# Pin the independent checker to the revision whose answers we interpret.
SOKONANODA = "https://github.com/intgrah/sokonanoda"
SOKONANODA_REVISION = "273cf2a279ca21e1800efc2bfa458030eae07bf5"
HOOK = Path(__file__).with_name("coverage.c")
SKIPPED = Path(__file__).with_name("coverage.list")
TOOLS = ("llvm-profdata", "llvm-cov")
# Lean's release options for C++ that `leanc --print-cflags`, meant for C, leaves out.
RELEASE = ("-std=c++20", "-stdlib=libc++", "-O3", "-DNDEBUG", "-DLEAN_MULTI_THREAD")
# As Lean's `RelWithAssert` build type compiles: optimized, with `lean_assert` checked.
ASSERTIONS = (
    "-std=c++20",
    "-stdlib=libc++",
    "-O3",
    "-DLEAN_DEBUG",
    "-DLEAN_MULTI_THREAD",
)
# AddressSanitizer and UndefinedBehaviorSanitizer, as in Lean's `sanitize` preset,
# stopping at the first report.
SANITIZE = "-fsanitize=address,undefined"
SANITIZERS = (SANITIZE, "-fno-sanitize-recover=all", "-fno-omit-frame-pointer", "-g")
# The coverage map leaves out system headers, which here are all but the kernel's.
COVERAGE = (
    "-fcoverage-mapping",
    "--system-header-prefix=",
    "--no-system-header-prefix=kernel/",
    f"-fprofile-list={SKIPPED}",
)
PROFILE = "-fprofile-instr-generate"
# As `leanc` passes to Clang, since not every platform uses all of its flags.
QUIET = "-Wno-unused-command-line-argument"


def run(*command: object) -> str:
    args = [str(arg) for arg in command]
    return subprocess.run(args, check=True, text=True, stdout=subprocess.PIPE).stdout


def fetch(commit: str, checkout: Path) -> Path:
    """Check out the kernel, and every header since it includes some of the others."""
    git = ("git", "-C", checkout)
    run("git", "init", "--quiet", checkout)
    run(*git, "remote", "add", "origin", LEAN)
    run(*git, "sparse-checkout", "set", "--no-cone", "/src/kernel/", "/src/**/*.h")
    run(*git, "fetch", "--quiet", "--depth=1", "--filter=blob:none", "origin", commit)
    run(*git, "checkout", "--quiet", "FETCH_HEAD")
    return checkout / "src"


def build_sokonanoda(scratch: Path, kernel: Path) -> dict[str, str]:
    """Build sokonanoda with the dependencies that its lock file names."""
    root = scratch / "sokonanoda"
    run(
        "cargo",
        "install",
        "--quiet",
        "--locked",
        "--git",
        SOKONANODA,
        "--rev",
        SOKONANODA_REVISION,
        "--root",
        root,
        "sokonanoda",
    )
    (root / "bin/sokonanoda").rename(kernel / "sokonanoda")
    return {
        "repository": SOKONANODA,
        "revision": SOKONANODA_REVISION,
        "rustc": run("rustc", "--version").splitlines()[0],
    }


def build(lean: Path, clang: str, scratch: Path) -> Path:
    commit = run(lean / "bin/lean", "--githash").strip()
    leanc = lean / "bin/leanc"
    cflags = run(leanc, "--print-cflags").split()
    ldflags = run(leanc, "--print-ldflags").split()
    source = fetch(commit, scratch / "lean4")
    kernel = scratch / "kernel"
    for directory in ("covered", "asserted", "sanitized", "kernel"):
        (scratch / directory).mkdir()

    def compile(file: Path, objects: str, *flags: object) -> Path:
        output = scratch / objects / f"{file.name}.o"
        run(clang, *cflags, QUIET, *flags, "-c", file, "-o", output)
        return output

    def covered(file: Path) -> Path:
        flags = (*RELEASE, *COVERAGE, f"-I{source}")
        if file == HOOK:
            flags = ()
        elif file.name == "environment.cpp":
            flags = (*flags, "-Dlean_add_decl=kernel_add_decl")
        return compile(file, "covered", PROFILE, *flags)

    def asserted(file: Path) -> Path:
        return compile(file, "asserted", *ASSERTIONS, f"-I{source}")

    def sanitized(file: Path) -> Path:
        return compile(file, "sanitized", *RELEASE, *SANITIZERS, f"-I{source}")

    units = list(source.glob("kernel/*.cpp"))
    with ThreadPoolExecutor() as pool:
        coverage = list(pool.map(covered, [*units, HOOK]))
        assertions = list(pool.map(asserted, units))
        sanitizers = list(pool.map(sanitized, units))
    # Lean links its own static checker, `leanchecker-paranoid`, like this.
    checker = (lean / "lib/lean/libLeanChecker.a", "-linitialize_minimal")
    libraries = (f"-L{lean / 'lib'}", *ldflags)
    run(clang, PROFILE, "-o", kernel / "leanchecker", *coverage, *checker, *libraries)
    run(clang, "-o", kernel / "leanchecker-assert", *assertions, *checker, *libraries)
    # As Lean's preset links, with the sanitizers' C++ runtime.
    runtime = (SANITIZE, "-fsanitize-link-c++-runtime")
    output = kernel / "leanchecker-sanitize"
    run(clang, *runtime, "-o", output, *sanitizers, *checker, *libraries)

    for tool in TOOLS:
        path = shutil.which(run(clang, f"-print-prog-name={tool}").strip())
        if path is None:
            raise SystemExit(f"{tool} is missing beside {clang}")
        (kernel / tool).symlink_to(path)
    version = run(clang, "--version").splitlines()[0]
    record = {
        "commit": commit,
        "clang": version,
        "flags": [*cflags, *RELEASE],
        "assertion_flags": [*cflags, *ASSERTIONS],
        "sanitizer_flags": [*cflags, *RELEASE, *SANITIZERS],
        "sokonanoda": build_sokonanoda(scratch, kernel),
    }
    (kernel / "kernel.json").write_text(json.dumps(record, indent=2) + "\n")
    return kernel


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    lean = os.environ.get("LIBAFL_LLM_LEAN")
    parser.add_argument(
        "--lean",
        type=Path,
        default=lean,
        required=lean is None,
        help="directory of the pinned Lean (default: $LIBAFL_LLM_LEAN)",
    )
    parser.add_argument("--clang", default="clang", help="default: %(default)s")
    parser.add_argument(
        "--output",
        type=Path,
        default=Path("target/kernel"),
        help="directory to replace (default: %(default)s)",
    )
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    # Keep the last good build until this one succeeds.
    with tempfile.TemporaryDirectory(dir=args.output.parent) as scratch:
        kernel = build(args.lean.resolve(), args.clang, Path(scratch))
        shutil.rmtree(args.output, ignore_errors=True)
        kernel.rename(args.output)


if __name__ == "__main__":
    main()

"""Offline checks for the kernel build, with stubs for Lean, Git and Clang."""

import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

BUILDER = Path(__file__).with_name("build_kernel.py")
STUBS = {
    "lean/bin/lean": "echo c0ffee",
    "lean/bin/leanc": """case "$1" in
--print-cflags) echo '-I include -fPIC' ;;
--print-ldflags) echo '-lLean -lleanrt' ;;
esac""",
    "bin/git": """[ "$1" = -C ] && [ "$3" = checkout ] || exit 0
mkdir -p "$2/src/kernel"
touch "$2/src/kernel/environment.cpp" "$2/src/kernel/level.cpp" "$2/src/kernel/level.h"
""",
    "bin/clang": """case "$*" in
--version) echo 'clang version 18'; exit ;;
-print-prog-name=*) echo "$(dirname "$0")/${1#*=}"; exit ;;
*"$BROKEN"*) [ -z "$BROKEN" ] || exit 1 ;;
esac
echo "$*" >> "$LOG"
while [ "$1" != -o ]; do shift; done
echo built > "$2" """,
    "bin/llvm-cov": "",
    "bin/llvm-profdata": "",
}


class BuildTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        for name, body in STUBS.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"#!/bin/sh\n{body}\n")
            path.chmod(0o700)

    def build(self, broken: str = "") -> int:
        env = {
            "PATH": f"{self.root / 'bin'}{os.pathsep}{os.environ['PATH']}",
            "LIBAFL_LLM_LEAN": str(self.root / "lean"),
            "LOG": str(self.root / "log"),
            "BROKEN": broken,
        }
        command = [sys.executable, BUILDER, "--output", self.root / "out/kernel"]
        result = subprocess.run(command, check=False, env=env, capture_output=True)
        return result.returncode

    def test_only_the_kernel_is_compiled_with_coverage(self) -> None:
        self.assertEqual(self.build(), 0)
        log = (self.root / "log").read_text().splitlines()
        commands = [shlex.split(line) for line in log]
        units = {
            Path(args[args.index("-c") + 1]).name: args
            for args in commands
            if "-c" in args
        }
        self.assertEqual(set(units), {"environment.cpp", "level.cpp", "coverage.c"})
        for name, args in units.items():
            self.assertIn("-fPIC", args)
            kernel = name.endswith(".cpp")
            self.assertEqual("-fcoverage-mapping" in args, kernel)
            self.assertEqual("-std=c++20" in args, kernel)
            renamed = "-Dlean_add_decl=kernel_add_decl" in args
            self.assertEqual(renamed, name == "environment.cpp")
        link = commands[-1]
        self.assertEqual(sum(arg.endswith(".o") for arg in link), 3)
        self.assertIn(str(self.root / "lean/lib/lean/libLeanChecker.a"), link)
        self.assertEqual(link[-2:], ["-lLean", "-lleanrt"])

    def test_the_build_records_its_origin_and_finds_the_matching_tools(self) -> None:
        self.assertEqual(self.build(), 0)
        kernel = self.root / "out/kernel"
        record = json.loads((kernel / "kernel.json").read_text())
        self.assertEqual(record["commit"], "c0ffee")
        self.assertEqual(record["clang"], "clang version 18")
        for tool in ("llvm-cov", "llvm-profdata"):
            self.assertEqual((kernel / tool).resolve(), self.root / "bin" / tool)

    def test_a_failed_build_keeps_the_last_one(self) -> None:
        self.assertEqual(self.build(), 0)
        kept = self.root / "out/kernel/kept"
        kept.touch()
        self.assertNotEqual(self.build(broken="level.cpp"), 0)
        self.assertTrue(kept.exists())
        self.assertEqual([p.name for p in (self.root / "out").iterdir()], ["kernel"])
        self.assertEqual(self.build(), 0)
        self.assertFalse(kept.exists())

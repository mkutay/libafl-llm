"""Offline checks for the build, with stubs for Lean, Git, Clang and Cargo."""

import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import build_kernel

BUILDER = Path(build_kernel.__file__)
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
    "bin/cargo": """case "$*" in
*"$BROKEN"*) [ -z "$BROKEN" ] || exit 1 ;;
esac
echo "$*" >> "$CARGO_LOG"
while [ "$1" != --root ]; do shift; done
mkdir -p "$2/bin"
echo built > "$2/bin/sokonanoda" """,
    "bin/rustc": "echo 'rustc 1.98.1 (abc 2026-12-01)'",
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
            "CARGO_LOG": str(self.root / "cargo.log"),
            "BROKEN": broken,
        }
        command = [sys.executable, BUILDER, "--output", self.root / "out/kernel"]
        result = subprocess.run(command, check=False, env=env, capture_output=True)
        return result.returncode

    def commands(self) -> tuple[dict[str, list[str]], dict[str, list[str]]]:
        """The compilations, by build and object as `covered/level.cpp`, and the
        links, by program."""
        lines = (self.root / "log").read_text().splitlines()
        compiled, linked = {}, {}
        for args in map(shlex.split, lines):
            output = Path(args[args.index("-o") + 1])
            if "-c" in args:
                compiled[f"{output.parent.name}/{output.stem}"] = args
            else:
                linked[output.name] = args
        return compiled, linked

    def test_only_the_kernel_is_compiled_with_coverage(self) -> None:
        self.assertEqual(self.build(), 0)
        compiled, linked = self.commands()
        covered = {
            name: args for name, args in compiled.items() if name.startswith("covered/")
        }
        units = {"covered/environment.cpp", "covered/level.cpp", "covered/coverage.c"}
        self.assertEqual(set(covered), units)
        for name, args in covered.items():
            self.assertIn("-fPIC", args)
            self.assertIn("-fprofile-instr-generate", args)
            kernel = name.endswith(".cpp")
            self.assertEqual("-fcoverage-mapping" in args, kernel)
            self.assertEqual("-std=c++20" in args, kernel)
            self.assertEqual("-DNDEBUG" in args, kernel)
            renamed = "-Dlean_add_decl=kernel_add_decl" in args
            self.assertEqual(renamed, name == "covered/environment.cpp")
        link = linked["leanchecker"]
        self.assertIn("-fprofile-instr-generate", link)
        self.assertEqual(sum(arg.endswith(".o") for arg in link), 3)
        self.assertIn(str(self.root / "lean/lib/lean/libLeanChecker.a"), link)
        self.assertEqual(link[-2:], ["-lLean", "-lleanrt"])

    def test_the_kernel_is_also_built_with_its_assertions(self) -> None:
        self.assertEqual(self.build(), 0)
        compiled, linked = self.commands()
        asserted = {
            name: args
            for name, args in compiled.items()
            if name.startswith("asserted/")
        }
        self.assertEqual(
            set(asserted), {"asserted/environment.cpp", "asserted/level.cpp"}
        )
        for args in asserted.values():
            self.assertIn("-fPIC", args)
            self.assertIn("-DLEAN_DEBUG", args)
            for flag in ("-DNDEBUG", "-fcoverage-mapping", "-fprofile-instr-generate"):
                self.assertNotIn(flag, args)
            self.assertNotIn("-Dlean_add_decl=kernel_add_decl", args)
        link = linked["leanchecker-assert"]
        self.assertNotIn("-fprofile-instr-generate", link)
        objects = [Path(arg) for arg in link if arg.endswith(".o")]
        self.assertEqual({path.parent.name for path in objects}, {"asserted"})
        self.assertEqual(len(objects), 2)
        self.assertEqual(link[-2:], ["-lLean", "-lleanrt"])

    def test_the_kernel_is_also_built_with_sanitizers(self) -> None:
        self.assertEqual(self.build(), 0)
        compiled, linked = self.commands()
        sanitized = {
            name: args
            for name, args in compiled.items()
            if name.startswith("sanitized/")
        }
        self.assertEqual(
            set(sanitized), {"sanitized/environment.cpp", "sanitized/level.cpp"}
        )
        for args in sanitized.values():
            for flag in ("-fPIC", "-O3", "-DNDEBUG", *build_kernel.SANITIZERS):
                self.assertIn(flag, args)
            for flag in ("-fcoverage-mapping", "-fprofile-instr-generate"):
                self.assertNotIn(flag, args)
            self.assertNotIn("-DLEAN_DEBUG", args)
            self.assertNotIn("-Dlean_add_decl=kernel_add_decl", args)
        link = linked["leanchecker-sanitize"]
        self.assertIn("-fsanitize=address,undefined", link)
        self.assertIn("-fsanitize-link-c++-runtime", link)
        self.assertNotIn("-fprofile-instr-generate", link)
        objects = [Path(arg) for arg in link if arg.endswith(".o")]
        self.assertEqual({path.parent.name for path in objects}, {"sanitized"})
        self.assertEqual(len(objects), 2)
        self.assertEqual(link[-2:], ["-lLean", "-lleanrt"])

    def test_the_build_records_its_origin_and_finds_the_matching_tools(self) -> None:
        self.assertEqual(self.build(), 0)
        kernel = self.root / "out/kernel"
        record = json.loads((kernel / "kernel.json").read_text())
        self.assertEqual(record["commit"], "c0ffee")
        self.assertEqual(record["clang"], "clang version 18")
        self.assertIn("-DNDEBUG", record["flags"])
        self.assertIn("-DLEAN_DEBUG", record["assertion_flags"])
        self.assertNotIn("-DNDEBUG", record["assertion_flags"])
        self.assertIn("-DNDEBUG", record["sanitizer_flags"])
        self.assertIn("-fsanitize=address,undefined", record["sanitizer_flags"])
        for tool in ("llvm-cov", "llvm-profdata"):
            self.assertEqual((kernel / tool).resolve(), self.root / "bin" / tool)

    def test_cargo_builds_sokonanoda_at_the_pinned_revision(self) -> None:
        self.assertEqual(self.build(), 0)
        args = shlex.split((self.root / "cargo.log").read_text())
        self.assertEqual(args[0], "install")
        self.assertIn("--locked", args)
        self.assertEqual(args[args.index("--git") + 1], build_kernel.SOKONANODA)
        self.assertEqual(
            args[args.index("--rev") + 1], build_kernel.SOKONANODA_REVISION
        )
        self.assertEqual(args[-1], "sokonanoda")
        kernel = self.root / "out/kernel"
        self.assertTrue((kernel / "sokonanoda").is_file())
        record = json.loads((kernel / "kernel.json").read_text())
        self.assertEqual(
            record["sokonanoda"],
            {
                "repository": build_kernel.SOKONANODA,
                "revision": build_kernel.SOKONANODA_REVISION,
                "rustc": "rustc 1.98.1 (abc 2026-12-01)",
            },
        )

    def test_a_failed_build_keeps_the_last_one(self) -> None:
        self.assertEqual(self.build(), 0)
        kept = self.root / "out/kernel/kept"
        kept.touch()
        for broken in ("level.cpp", "sokonanoda"):
            self.assertNotEqual(self.build(broken=broken), 0)
            self.assertTrue(kept.exists())
            self.assertEqual(
                [p.name for p in (self.root / "out").iterdir()], ["kernel"]
            )
        self.assertEqual(self.build(), 0)
        self.assertFalse(kept.exists())

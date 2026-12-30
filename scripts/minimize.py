"""Minimize a LeanExport (.ndjson) lead while preserving checker verdicts.

Reduces an export in four de-Bruijn- and DAG-safe passes:
  1. Binary-searches the shortest declaration prefix that triggers the target.
  2. Shrinks unshared subterms, constructors and unused universe parameters of
     the final declaration (path-copying shared DAG nodes so earlier
     declarations stay intact).
  3. Stubs preceding `thm`, `def` and `opaque` declarations to `axiom`s in
     reverse topological order (unless `--no-axioms` or a `--verified` checker
     requires definitions) and prunes unreachable declarations.
  4. Runs delta-debugging (`ddmin`) over remaining declarations and repeats
     target shrinking until a fixed point.
"""

import argparse
import copy
import json
import os
import subprocess
import tempfile
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path

INPUT = "input.ndjson"

PANICS = (
    "PANIC at ",
    "INTERNAL PANIC: ",
    "thread '",
    "LEAN ASSERTION VIOLATION",
)

Rule = tuple[int, str, str]

LEANCHECKER_ARGS = ("--from-export", INPUT)
LEANCHECKER_RULES: tuple[Rule, ...] = (
    (0, "Lean default kernel accepts the solution", "accepted"),
    (1, "Lean default kernel rejects the solution: ", "rejected"),
    (1, "uncaught exception: line ", "parse_error"),
    (1, "uncaught exception: no such file", "setup_error"),
    (1, "uncaught exception: permission denied", "setup_error"),
)

CON_ARGS = ("--verified", "--jobs=1", INPUT)
CON_LECHE_RULES: tuple[Rule, ...] = (
    (0, "con-leche: accepted ", "accepted"),
    (1, f"con-leche: invalid: {INPUT}:", "parse_error"),
    (1, "con-leche: invalid: ", "rejected"),
    (2, "con-leche: not implemented yet: ", "unsupported"),
    (3, "con-leche: internal error: no such file", "setup_error"),
    (3, "con-leche: internal error: permission", "setup_error"),
    (3, "con-leche: unknown option ", "setup_error"),
)
CON_RON_RULES: tuple[Rule, ...] = (
    (0, "con-ron: accepted ", "accepted"),
    (1, f"con-ron: invalid: {INPUT}:", "parse_error"),
    (1, "con-ron: rejected: ", "rejected"),
    (2, "con-ron: declined: ", "unsupported"),
    (3, f"con-ron: {INPUT}: ", "setup_error"),
    (3, "con-ron: unknown option ", "setup_error"),
)
SOKONANODA_ARGS = (
    "--nat-extension",
    "--string-extension",
    "--axiom-allow-all",
    "--threads=1",
    INPUT,
)
SOKONANODA_RULES: tuple[Rule, ...] = (
    (0, "checked ", "accepted"),
    (1, "rejected: ", "rejected"),
    (1, "Failed to open export file: ", "setup_error"),
    (1, "Failed to map export file: ", "setup_error"),
    (1, "run with `--help` for command-line options", "parse_error"),
    (2, "declined: ", "unsupported"),
    (2, "error: ", "setup_error"),
)

VERDICTS = frozenset(
    {
        "accepted",
        "rejected",
        "panic",
        "parse_error",
        "setup_error",
        "unsupported",
        "signal",
        "timeout",
        "unknown",
    }
)


@dataclass(frozen=True)
class CheckerSpec:
    name: str
    binary: Path
    args: tuple[str, ...]
    env: tuple[tuple[str, str], ...]
    rules: tuple[Rule, ...]


@dataclass(frozen=True)
class CheckOutput:
    verdict: str
    output: str


def interpret(
    returncode: int | None, stdout: str, stderr: str, rules: Sequence[Rule]
) -> str:
    """Classify a checker process run using the same precedence as checkers.rs."""
    if returncode is None:
        return "timeout"
    lines = [*stdout.splitlines(), *stderr.splitlines()]
    if any(line.startswith(prefix) for line in lines for prefix in PANICS):
        return "panic"
    if returncode < 0:
        return "signal"
    for code, prefix, verdict in rules:
        if returncode == code and any(line.startswith(prefix) for line in lines):
            return verdict
    return "unknown"


def resolve_checker(
    name: str,
    lean: Path | None,
    kernel: Path,
    release: Path | None,
) -> CheckerSpec:
    def need_lean() -> Path:
        if lean is None:
            raise ValueError(f"checker '{name}' requires --lean or $LIBAFL_LLM_LEAN")
        return lean

    def need_release() -> Path:
        if release is None:
            raise ValueError(
                "checker 'release' requires --release or $LIBAFL_LLM_RELEASE"
            )
        return release

    match name:
        case "official":
            binary = need_lean() / "bin/leanchecker"
            return CheckerSpec(name, binary, LEANCHECKER_ARGS, (), LEANCHECKER_RULES)
        case "paranoid":
            binary = need_lean() / "bin/leanchecker-paranoid"
            return CheckerSpec(name, binary, LEANCHECKER_ARGS, (), LEANCHECKER_RULES)
        case "assertions":
            binary = kernel / "leanchecker-assert"
            return CheckerSpec(name, binary, LEANCHECKER_ARGS, (), LEANCHECKER_RULES)
        case "sanitizers":
            binary = kernel / "leanchecker-sanitize"
            env = (
                ("ASAN_OPTIONS", "abort_on_error=1:detect_leaks=0:use_sigaltstack=0"),
                ("UBSAN_OPTIONS", "abort_on_error=1:print_stacktrace=1"),
            )
            return CheckerSpec(name, binary, LEANCHECKER_ARGS, env, LEANCHECKER_RULES)
        case "con-leche":
            binary = need_lean() / "bin/con-leche"
            return CheckerSpec(name, binary, CON_ARGS, (), CON_LECHE_RULES)
        case "con-ron":
            binary = need_lean() / "bin/con-ron"
            return CheckerSpec(name, binary, CON_ARGS, (), CON_RON_RULES)
        case "sokonanoda":
            binary = kernel / "sokonanoda"
            return CheckerSpec(name, binary, SOKONANODA_ARGS, (), SOKONANODA_RULES)
        case "release":
            binary = need_release() / "bin/leanchecker"
            return CheckerSpec(name, binary, LEANCHECKER_ARGS, (), LEANCHECKER_RULES)
        case _:
            raise ValueError(f"unknown checker '{name}'")


def run_checker(
    spec: CheckerSpec, export: bytes, work: Path, timeout_s: float
) -> CheckOutput:
    (work / INPUT).write_bytes(export)
    try:
        done = subprocess.run(
            [str(spec.binary), *spec.args],
            cwd=work,
            env=dict(spec.env),
            capture_output=True,
            text=True,
            errors="replace",
            timeout=timeout_s,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        out = (exc.stdout or "") if isinstance(exc.stdout, str) else ""
        err = (exc.stderr or "") if isinstance(exc.stderr, str) else ""
        return CheckOutput("timeout", f"{out}\n{err}".strip())
    verdict = interpret(done.returncode, done.stdout, done.stderr, spec.rules)
    return CheckOutput(verdict, f"{done.stdout}\n{done.stderr}".strip())


class Export:
    """A parsed lean4export v3 (.ndjson) DAG of names, levels, expressions and declarations."""

    def __init__(
        self,
        header: dict | None,
        names: dict[int, dict],
        levels: dict[int, dict],
        exprs: dict[int, dict],
        decls: list[dict],
    ) -> None:
        self.header = header
        self.names = names
        self.levels = levels
        self.exprs = exprs
        self.decls = decls

    @classmethod
    def parse(cls, raw: bytes) -> "Export":
        header: dict | None = None
        names: dict[int, dict] = {}
        levels: dict[int, dict] = {}
        exprs: dict[int, dict] = {}
        decls: list[dict] = []
        for line in raw.decode("utf-8").splitlines():
            if not line.strip():
                continue
            row = json.loads(line)
            if "meta" in row:
                header = row
            elif "in" in row:
                names[int(row["in"])] = row
            elif "il" in row:
                levels[int(row["il"])] = row
            elif "ie" in row:
                exprs[int(row["ie"])] = row
            else:
                decls.append(row)
        if not decls:
            raise ValueError("export contains no declarations")
        return cls(header, names, levels, exprs, decls)

    def clone(self) -> "Export":
        return Export(
            copy.deepcopy(self.header),
            copy.deepcopy(self.names),
            copy.deepcopy(self.levels),
            copy.deepcopy(self.exprs),
            copy.deepcopy(self.decls),
        )

    def name_str(self, idx: int) -> str:
        parts: list[str] = []
        cur = idx
        while cur != 0:
            row = self.names[cur]
            if "str" in row:
                parts.append(str(row["str"]["str"]))
                cur = int(row["str"]["pre"])
            else:
                parts.append(str(row["num"]["i"]))
                cur = int(row["num"]["pre"])
        return ".".join(reversed(parts))

    def new_expr(self, payload: dict) -> int:
        eid = max(self.exprs.keys(), default=-1) + 1
        row = copy.deepcopy(payload)
        row["ie"] = eid
        self.exprs[eid] = row
        return eid

    def decl_defined_names(self, decl: dict) -> set[int]:
        kind, body = next(iter(decl.items()))
        if kind == "inductive":
            defined: set[int] = set()
            for t in body.get("types", ()):
                defined.add(int(t["name"]))
            for c in body.get("ctors", ()):
                defined.add(int(c["name"]))
            for r in body.get("recs", ()):
                defined.add(int(r["name"]))
            return defined
        if "name" in body:
            return {int(body["name"])}
        return set()

    def decl_expr_roots(self, decl: dict) -> list[int]:
        kind, body = next(iter(decl.items()))
        if kind == "inductive":
            roots: list[int] = []
            for t in body.get("types", ()):
                roots.append(int(t["type"]))
            for c in body.get("ctors", ()):
                roots.append(int(c["type"]))
            for r in body.get("recs", ()):
                roots.append(int(r["type"]))
                for rule in r.get("rules", ()):
                    roots.append(int(rule["rhs"]))
            return roots
        out: list[int] = []
        if "type" in body:
            out.append(int(body["type"]))
        if "value" in body:
            out.append(int(body["value"]))
        return out

    def decl_used_const_names(self, decl: dict) -> set[int]:
        used: set[int] = set()
        seen: set[int] = set()
        stack = self.decl_expr_roots(decl)
        while stack:
            eid = stack.pop()
            if eid in seen:
                continue
            seen.add(eid)
            e = self.exprs[eid]
            if "const" in e:
                used.add(int(e["const"]["name"]))
            elif "proj" in e:
                used.add(int(e["proj"]["typeName"]))
                stack.append(int(e["proj"]["struct"]))
            elif "app" in e:
                stack.append(int(e["app"]["fn"]))
                stack.append(int(e["app"]["arg"]))
            elif "lam" in e or "forallE" in e:
                b = e.get("lam") or e["forallE"]
                stack.append(int(b["type"]))
                stack.append(int(b["body"]))
            elif "letE" in e:
                b = e["letE"]
                stack.append(int(b["type"]))
                stack.append(int(b["value"]))
                stack.append(int(b["body"]))
            elif "mdata" in e:
                stack.append(int(e["mdata"]["expr"]))
        return used

    def used_level_params(self, roots: Sequence[int]) -> set[int]:
        params: set[int] = set()
        seen_e: set[int] = set()
        seen_l: set[int] = set()

        def visit_l(lid: int) -> None:
            lstack = [lid]
            while lstack:
                cur = lstack.pop()
                if cur == 0 or cur in seen_l:
                    continue
                seen_l.add(cur)
                row = self.levels[cur]
                if "param" in row:
                    params.add(int(row["param"]))
                elif "succ" in row:
                    lstack.append(int(row["succ"]))
                elif "max" in row:
                    lstack.extend(int(x) for x in row["max"])
                elif "imax" in row:
                    lstack.extend(int(x) for x in row["imax"])

        stack = list(roots)
        while stack:
            eid = stack.pop()
            if eid in seen_e:
                continue
            seen_e.add(eid)
            e = self.exprs[eid]
            if "sort" in e:
                visit_l(int(e["sort"]))
            elif "const" in e:
                for lid in e["const"]["us"]:
                    visit_l(int(lid))
            elif "app" in e:
                stack.append(int(e["app"]["fn"]))
                stack.append(int(e["app"]["arg"]))
            elif "lam" in e or "forallE" in e:
                b = e.get("lam") or e["forallE"]
                stack.append(int(b["type"]))
                stack.append(int(b["body"]))
            elif "letE" in e:
                b = e["letE"]
                stack.append(int(b["type"]))
                stack.append(int(b["value"]))
                stack.append(int(b["body"]))
            elif "proj" in e:
                stack.append(int(e["proj"]["struct"]))
            elif "mdata" in e:
                stack.append(int(e["mdata"]["expr"]))
        return params

    def serialize(self, decls: Sequence[dict] | None = None) -> bytes:
        """Emit a compact, topologically ordered, hash-consed .ndjson export."""
        kept = self.decls if decls is None else list(decls)
        out_lines: list[str] = []
        if self.header is not None:
            out_lines.append(json.dumps(self.header, separators=(",", ":")))

        nmap: dict[int, int] = {0: 0}
        n_key_to_id: dict[tuple[str, int, str | int], int] = {}

        def emit_n(old: int) -> int:
            if old in nmap:
                return nmap[old]
            row = self.names[old]
            if "str" in row:
                pre = emit_n(int(row["str"]["pre"]))
                s = str(row["str"]["str"])
                key: tuple[str, int, str | int] = ("s", pre, s)
                if key in n_key_to_id:
                    nmap[old] = n_key_to_id[key]
                    return nmap[old]
                nid = len(n_key_to_id) + 1
                n_key_to_id[key] = nid
                nmap[old] = nid
                out_lines.append(
                    json.dumps(
                        {"in": nid, "str": {"pre": pre, "str": s}},
                        separators=(",", ":"),
                    )
                )
                return nid
            pre = emit_n(int(row["num"]["pre"]))
            num = int(row["num"]["i"])
            key = ("n", pre, num)
            if key in n_key_to_id:
                nmap[old] = n_key_to_id[key]
                return nmap[old]
            nid = len(n_key_to_id) + 1
            n_key_to_id[key] = nid
            nmap[old] = nid
            out_lines.append(
                json.dumps(
                    {"in": nid, "num": {"i": num, "pre": pre}}, separators=(",", ":")
                )
            )
            return nid

        lmap: dict[int, int] = {0: 0}
        l_key_to_id: dict[tuple, int] = {}

        def emit_l(old: int) -> int:
            if old in lmap:
                return lmap[old]
            row = self.levels[old]
            if "succ" in row:
                inner = emit_l(int(row["succ"]))
                key: tuple = ("succ", inner)
                payload: dict = {"succ": inner}
            elif "max" in row:
                pair = [emit_l(int(x)) for x in row["max"]]
                key = ("max", *pair)
                payload = {"max": pair}
            elif "imax" in row:
                pair = [emit_l(int(x)) for x in row["imax"]]
                key = ("imax", *pair)
                payload = {"imax": pair}
            elif "param" in row:
                p = emit_n(int(row["param"]))
                key = ("param", p)
                payload = {"param": p}
            else:
                raise ValueError(f"unsupported level node: {row}")
            if key in l_key_to_id:
                lmap[old] = l_key_to_id[key]
                return lmap[old]
            lid = len(l_key_to_id) + 1
            l_key_to_id[key] = lid
            lmap[old] = lid
            out_lines.append(json.dumps({"il": lid, **payload}, separators=(",", ":")))
            return lid

        emap: dict[int, int] = {}
        e_key_to_id: dict[str, int] = {}

        def emit_e(old: int) -> int:
            if old in emap:
                return emap[old]
            row = self.exprs[old]
            if "bvar" in row:
                payload: dict = {"bvar": int(row["bvar"])}
            elif "sort" in row:
                payload = {"sort": emit_l(int(row["sort"]))}
            elif "const" in row:
                c = row["const"]
                payload = {
                    "const": {
                        "name": emit_n(int(c["name"])),
                        "us": [emit_l(int(u)) for u in c["us"]],
                    }
                }
            elif "app" in row:
                a = row["app"]
                payload = {
                    "app": {"fn": emit_e(int(a["fn"])), "arg": emit_e(int(a["arg"]))}
                }
            elif "lam" in row:
                b = row["lam"]
                payload = {
                    "lam": {
                        "binderInfo": b["binderInfo"],
                        "body": emit_e(int(b["body"])),
                        "name": emit_n(int(b["name"])),
                        "type": emit_e(int(b["type"])),
                    }
                }
            elif "forallE" in row:
                b = row["forallE"]
                payload = {
                    "forallE": {
                        "binderInfo": b["binderInfo"],
                        "body": emit_e(int(b["body"])),
                        "name": emit_n(int(b["name"])),
                        "type": emit_e(int(b["type"])),
                    }
                }
            elif "letE" in row:
                b = row["letE"]
                let_body: dict = {
                    "body": emit_e(int(b["body"])),
                    "name": emit_n(int(b["name"])),
                    "nondep": bool(b["nondep"]),
                    "type": emit_e(int(b["type"])),
                    "value": emit_e(int(b["value"])),
                }
                payload = {"letE": let_body}
            elif "proj" in row:
                p = row["proj"]
                payload = {
                    "proj": {
                        "idx": int(p["idx"]),
                        "struct": emit_e(int(p["struct"])),
                        "typeName": emit_n(int(p["typeName"])),
                    }
                }
            elif "natVal" in row:
                payload = {"natVal": row["natVal"]}
            elif "strVal" in row:
                payload = {"strVal": row["strVal"]}
            elif "mdata" in row:
                payload = {
                    "mdata": {
                        "data": row["mdata"]["data"],
                        "expr": emit_e(int(row["mdata"]["expr"])),
                    }
                }
            else:
                raise ValueError(f"unsupported expression node: {row}")
            canonical_key = json.dumps(payload, sort_keys=True, separators=(",", ":"))
            if canonical_key in e_key_to_id:
                emap[old] = e_key_to_id[canonical_key]
                return emap[old]
            eid = len(e_key_to_id)
            e_key_to_id[canonical_key] = eid
            emap[old] = eid
            out_lines.append(json.dumps({"ie": eid, **payload}, separators=(",", ":")))
            return eid

        serialized_decls: list[str] = []
        for decl in kept:
            d = copy.deepcopy(decl)
            kind, body = next(iter(d.items()))
            if kind == "inductive":
                for t in body.get("types", ()):
                    t["name"] = emit_n(int(t["name"]))
                    t["all"] = [emit_n(int(n)) for n in t.get("all", ())]
                    t["ctors"] = [emit_n(int(n)) for n in t.get("ctors", ())]
                    t["levelParams"] = [
                        emit_n(int(p)) for p in t.get("levelParams", ())
                    ]
                    t["type"] = emit_e(int(t["type"]))
                for c in body.get("ctors", ()):
                    c["name"] = emit_n(int(c["name"]))
                    c["induct"] = emit_n(int(c["induct"]))
                    c["levelParams"] = [
                        emit_n(int(p)) for p in c.get("levelParams", ())
                    ]
                    c["type"] = emit_e(int(c["type"]))
                for r in body.get("recs", ()):
                    r["name"] = emit_n(int(r["name"]))
                    r["all"] = [emit_n(int(n)) for n in r.get("all", ())]
                    r["levelParams"] = [
                        emit_n(int(p)) for p in r.get("levelParams", ())
                    ]
                    r["type"] = emit_e(int(r["type"]))
                    for rule in r.get("rules", ()):
                        rule["ctor"] = emit_n(int(rule["ctor"]))
                        rule["rhs"] = emit_e(int(rule["rhs"]))
            else:
                if "name" in body:
                    body["name"] = emit_n(int(body["name"]))
                if "levelParams" in body:
                    body["levelParams"] = [emit_n(int(p)) for p in body["levelParams"]]
                if "all" in body:
                    body["all"] = [emit_n(int(n)) for n in body["all"]]
                if "type" in body:
                    body["type"] = emit_e(int(body["type"]))
                if "value" in body:
                    body["value"] = emit_e(int(body["value"]))
            serialized_decls.append(json.dumps(d, separators=(",", ":")))

        out_lines.extend(serialized_decls)
        return ("\n".join(out_lines) + "\n").encode("utf-8")

    def lower_bvars(self, root: int, cutoff: int = 0) -> int | None:
        """Lower free bvars above `cutoff` by 1, returning None if `bvar == cutoff` is used."""
        memo: dict[tuple[int, int], int | None] = {}

        def visit(eid: int, depth: int) -> int | None:
            key = (eid, depth)
            if key in memo:
                return memo[key]
            e = self.exprs[eid]
            if "bvar" in e:
                idx = int(e["bvar"])
                if idx == depth:
                    memo[key] = None
                    return None
                res = eid if idx < depth else self.new_expr({"bvar": idx - 1})
                memo[key] = res
                return res
            if any(k in e for k in ("sort", "const", "natVal", "strVal")):
                memo[key] = eid
                return eid
            if "app" in e:
                fn = visit(int(e["app"]["fn"]), depth)
                arg = visit(int(e["app"]["arg"]), depth)
                if fn is None or arg is None:
                    memo[key] = None
                    return None
                res = (
                    eid
                    if (fn == e["app"]["fn"] and arg == e["app"]["arg"])
                    else self.new_expr({"app": {"fn": fn, "arg": arg}})
                )
                memo[key] = res
                return res
            for bk in ("lam", "forallE"):
                if bk in e:
                    b = e[bk]
                    ty = visit(int(b["type"]), depth)
                    body = visit(int(b["body"]), depth + 1)
                    if ty is None or body is None:
                        memo[key] = None
                        return None
                    res = (
                        eid
                        if (ty == b["type"] and body == b["body"])
                        else self.new_expr(
                            {
                                bk: {
                                    "binderInfo": b["binderInfo"],
                                    "body": body,
                                    "name": b["name"],
                                    "type": ty,
                                }
                            }
                        )
                    )
                    memo[key] = res
                    return res
            if "letE" in e:
                b = e["letE"]
                ty = visit(int(b["type"]), depth)
                val = visit(int(b["value"]), depth)
                body = visit(int(b["body"]), depth + 1)
                if ty is None or val is None or body is None:
                    memo[key] = None
                    return None
                res = (
                    eid
                    if (ty == b["type"] and val == b["value"] and body == b["body"])
                    else self.new_expr(
                        {
                            "letE": {
                                "body": body,
                                "name": b["name"],
                                "nondep": b["nondep"],
                                "type": ty,
                                "value": val,
                            }
                        }
                    )
                )
                memo[key] = res
                return res
            if "proj" in e:
                p = e["proj"]
                s = visit(int(p["struct"]), depth)
                if s is None:
                    memo[key] = None
                    return None
                res = (
                    eid
                    if s == p["struct"]
                    else self.new_expr(
                        {
                            "proj": {
                                "idx": p["idx"],
                                "struct": s,
                                "typeName": p["typeName"],
                            }
                        }
                    )
                )
                memo[key] = res
                return res
            if "mdata" in e:
                inner = visit(int(e["mdata"]["expr"]), depth)
                if inner is None:
                    memo[key] = None
                    return None
                res = (
                    eid
                    if inner == e["mdata"]["expr"]
                    else self.new_expr(
                        {"mdata": {"data": e["mdata"]["data"], "expr": inner}}
                    )
                )
                memo[key] = res
                return res
            memo[key] = None
            return None

        return visit(root, cutoff)

    def pretty_decls(self) -> list[str]:
        """Human-readable summary of each declaration in the export."""

        def show_l(lid: int) -> str:
            if lid == 0:
                return "0"
            row = self.levels[lid]
            if "param" in row:
                return self.name_str(int(row["param"]))
            if "succ" in row:
                inner = show_l(int(row["succ"]))
                return str(int(inner) + 1) if inner.isdigit() else f"({inner} + 1)"
            if "max" in row:
                a, b = (show_l(int(x)) for x in row["max"])
                return f"(max {a} {b})"
            if "imax" in row:
                a, b = (show_l(int(x)) for x in row["imax"])
                return f"(imax {a} {b})"
            return "?"

        def show_e(eid: int) -> str:
            e = self.exprs[eid]
            if "bvar" in e:
                return f"#{e['bvar']}"
            if "sort" in e:
                lvl = show_l(int(e["sort"]))
                return "Prop" if lvl == "0" else f"Sort {lvl}"
            if "const" in e:
                nm = self.name_str(int(e["const"]["name"]))
                us = [show_l(int(u)) for u in e["const"]["us"]]
                return f"{nm}.{{{', '.join(us)}}}" if us else nm
            if "natVal" in e:
                return str(e["natVal"])
            if "strVal" in e:
                return json.dumps(e["strVal"])
            if "app" in e:
                args: list[int] = []
                cur_id = eid
                while "app" in self.exprs[cur_id]:
                    args.append(int(self.exprs[cur_id]["app"]["arg"]))
                    cur_id = int(self.exprs[cur_id]["app"]["fn"])
                rendered = " ".join(
                    [show_e(cur_id), *(show_e(a) for a in reversed(args))]
                )
                return f"({rendered})"
            for bk, kw in (("lam", "fun"), ("forallE", "forall")):
                if bk in e:
                    b = e[bk]
                    nm = self.name_str(int(b["name"])) or "_"
                    return f"({kw} ({nm} : {show_e(int(b['type']))}), {show_e(int(b['body']))})"
            if "letE" in e:
                b = e["letE"]
                nm = self.name_str(int(b["name"])) or "_"
                return (
                    f"(let {nm} : {show_e(int(b['type']))} := {show_e(int(b['value']))}; "
                    f"{show_e(int(b['body']))})"
                )
            if "proj" in e:
                return f"({show_e(int(e['proj']['struct']))}).{e['proj']['idx']}"
            if "mdata" in e:
                return show_e(int(e["mdata"]["expr"]))
            return "?"

        lines: list[str] = []
        for decl in self.decls:
            kind, body = next(iter(decl.items()))
            if kind == "inductive":
                by_ind: dict[int, list[dict]] = {
                    int(t["name"]): [] for t in body.get("types", ())
                }
                for c in body.get("ctors", ()):
                    by_ind.setdefault(int(c["induct"]), []).append(c)
                for t in body.get("types", ()):
                    tid = int(t["name"])
                    ctors = ", ".join(
                        f"{self.name_str(int(c['name']))} : {show_e(int(c['type']))}"
                        for c in by_ind.get(tid, ())
                    )
                    lines.append(
                        f"inductive {self.name_str(tid)} : {show_e(int(t['type']))} := [{ctors}]"
                    )
            else:
                nm = self.name_str(int(body["name"]))
                ty = f" : {show_e(int(body['type']))}" if "type" in body else ""
                val = f" := {show_e(int(body['value']))}" if "value" in body else ""
                lines.append(f"{kind} {nm}{ty}{val}")
        return lines


Predicate = Callable[[bytes], bool]


def ddmin_declarations(
    export: Export, decls: list[dict], pred: Predicate
) -> list[dict]:
    items = list(decls)
    n = 2
    while len(items) >= 2:
        chunk_size = max(1, len(items) // n)
        chunks = [items[i : i + chunk_size] for i in range(0, len(items), chunk_size)]
        reduced = False
        for idx in range(len(chunks) - 1, -1, -1):
            candidate = [
                item for j, chunk in enumerate(chunks) if j != idx for item in chunk
            ]
            if candidate and pred(export.serialize(candidate)):
                items = candidate
                n = max(n - 1, 2)
                reduced = True
                break
        if not reduced:
            if n >= len(items):
                break
            n = min(len(items), n * 2)
    return items


def prune_unreachable(export: Export, decls: list[dict]) -> list[dict]:
    """Keep the final declaration and every preceding declaration it transitively names."""
    if len(decls) <= 1:
        return list(decls)
    needed = export.decl_used_const_names(decls[-1])
    kept_rev = [decls[-1]]
    for decl in reversed(decls[:-1]):
        if export.decl_defined_names(decl) & needed:
            kept_rev.append(decl)
            needed |= export.decl_used_const_names(decl)
    kept_rev.reverse()
    return kept_rev


def shrink_target_decl(export: Export, pred: Predicate) -> Export:
    """Path-copy and shrink subterms, constructors and levelParams of the final declaration."""
    cur_bytes = export.serialize()
    cur = Export.parse(cur_bytes)

    # 1. Try pruning constructors if the final declaration is an inductive with >1 constructor.
    last_kind, last_body = next(iter(cur.decls[-1].items()))
    if last_kind == "inductive":
        changed_ctor = True
        while changed_ctor and len(last_body.get("ctors", ())) > 1:
            changed_ctor = False
            ctors = list(last_body["ctors"])
            for idx in range(len(ctors) - 1, -1, -1):
                removed_name = int(ctors[idx]["name"])
                trial_decl = copy.deepcopy(cur.decls[-1])
                t_body = trial_decl["inductive"]
                t_body["ctors"] = [c for j, c in enumerate(ctors) if j != idx]
                for t in t_body.get("types", ()):
                    t["ctors"] = [
                        n for n in t.get("ctors", ()) if int(n) != removed_name
                    ]
                for r in t_body.get("recs", ()):
                    r["rules"] = [
                        rule
                        for rule in r.get("rules", ())
                        if int(rule["ctor"]) != removed_name
                    ]
                    r["numMinors"] = len(r["rules"])
                trial_bytes = cur.serialize([*cur.decls[:-1], trial_decl])
                if len(trial_bytes) < len(cur_bytes) and pred(trial_bytes):
                    cur_bytes = trial_bytes
                    cur = Export.parse(cur_bytes)
                    last_kind, last_body = next(iter(cur.decls[-1].items()))
                    changed_ctor = True
                    break

    # 2. Shrink expression subtrees reachable from the final declaration via path-copying,
    #    so shared DAG nodes used by preceding declarations are never mutated.
    def shrink_root(
        exp: Export, getter: Callable[[dict], int], setter: Callable[[dict, int], None]
    ) -> Export | None:
        prop_id = exp.new_expr({"sort": 0})

        def candidates(eid: int) -> list[int]:
            e = exp.exprs[eid]
            out: list[int] = []
            if e != {"ie": eid, "sort": 0}:
                out.append(prop_id)
            if "mdata" in e:
                out.append(int(e["mdata"]["expr"]))
            elif "proj" in e:
                out.append(int(e["proj"]["struct"]))
            elif "app" in e:
                fn_id = int(e["app"]["fn"])
                out.append(fn_id)
                cur_id = eid
                while "app" in exp.exprs[cur_id]:
                    arg_id = int(exp.exprs[cur_id]["app"]["arg"])
                    if arg_id not in out:
                        out.append(arg_id)
                    cur_id = int(exp.exprs[cur_id]["app"]["fn"])
                if cur_id not in out:
                    out.append(cur_id)
            elif "letE" in e:
                b = e["letE"]
                lowered = exp.lower_bvars(int(b["body"]))
                if lowered is not None:
                    out.append(lowered)
                out.append(int(b["value"]))
            elif "lam" in e or "forallE" in e:
                b = e.get("lam") or e["forallE"]
                lowered = exp.lower_bvars(int(b["body"]))
                if lowered is not None:
                    out.append(lowered)
                out.append(int(b["type"]))
            return out

        def try_replace(node_id: int, build: Callable[[int], int]) -> int | None:
            for cand in candidates(node_id):
                if cand == node_id:
                    continue
                top_id = build(cand)
                trial_decl = copy.deepcopy(exp.decls[-1])
                setter(trial_decl, top_id)
                trial_bytes = exp.serialize([*exp.decls[:-1], trial_decl])
                if len(trial_bytes) < len(cur_bytes) and pred(trial_bytes):
                    return top_id

            e = exp.exprs[node_id]
            if "app" in e:
                fn_id, arg_id = int(e["app"]["fn"]), int(e["app"]["arg"])
                res = try_replace(
                    fn_id,
                    lambda sub: build(
                        exp.new_expr({"app": {"fn": sub, "arg": arg_id}})
                    ),
                )
                if res is not None:
                    return res
                return try_replace(
                    arg_id,
                    lambda sub: build(exp.new_expr({"app": {"fn": fn_id, "arg": sub}})),
                )
            if "letE" in e:
                b = e["letE"]
                for field in ("body", "value", "type"):
                    res = try_replace(
                        int(b[field]),
                        lambda sub, f=field, b=b: build(
                            exp.new_expr({"letE": {**b, f: sub}})
                        ),
                    )
                    if res is not None:
                        return res
                return None
            if "lam" in e or "forallE" in e:
                bk = "lam" if "lam" in e else "forallE"
                b = e[bk]
                for field in ("body", "type"):
                    res = try_replace(
                        int(b[field]),
                        lambda sub, f=field, bk=bk, b=b: build(
                            exp.new_expr({bk: {**b, f: sub}})
                        ),
                    )
                    if res is not None:
                        return res
                return None
            if "proj" in e:
                p = e["proj"]
                return try_replace(
                    int(p["struct"]),
                    lambda sub, p=p: build(
                        exp.new_expr(
                            {
                                "proj": {
                                    "idx": p["idx"],
                                    "struct": sub,
                                    "typeName": p["typeName"],
                                }
                            }
                        )
                    ),
                )
            if "mdata" in e:
                m = e["mdata"]
                return try_replace(
                    int(m["expr"]),
                    lambda sub, m=m: build(
                        exp.new_expr({"mdata": {"data": m["data"], "expr": sub}})
                    ),
                )
            return None

        root_id = getter(exp.decls[-1])
        replaced = try_replace(root_id, lambda sub: sub)
        if replaced is None:
            return None
        updated_decl = copy.deepcopy(exp.decls[-1])
        setter(updated_decl, replaced)
        new_bytes = exp.serialize([*exp.decls[:-1], updated_decl])
        return Export.parse(new_bytes)

    progress = True
    while progress:
        progress = False
        kind, body = next(iter(cur.decls[-1].items()))
        accessors: list[tuple[Callable[[dict], int], Callable[[dict, int], None]]] = []
        if kind == "inductive":
            for idx in range(len(body.get("ctors", ()))):
                accessors.append(
                    (
                        lambda d, i=idx: int(d["inductive"]["ctors"][i]["type"]),
                        lambda d, v, i=idx: d["inductive"]["ctors"][i].__setitem__(
                            "type", v
                        ),
                    )
                )
            for idx in range(len(body.get("types", ()))):
                accessors.append(
                    (
                        lambda d, i=idx: int(d["inductive"]["types"][i]["type"]),
                        lambda d, v, i=idx: d["inductive"]["types"][i].__setitem__(
                            "type", v
                        ),
                    )
                )
        else:
            if "value" in body:
                accessors.append(
                    (
                        lambda d, k=kind: int(d[k]["value"]),
                        lambda d, v, k=kind: d[k].__setitem__("value", v),
                    )
                )
            if "type" in body:
                accessors.append(
                    (
                        lambda d, k=kind: int(d[k]["type"]),
                        lambda d, v, k=kind: d[k].__setitem__("type", v),
                    )
                )

        for getter, setter in accessors:
            working = cur.clone()
            nxt = shrink_root(working, getter, setter)
            if nxt is not None:
                cur = nxt
                cur_bytes = cur.serialize()
                progress = True
                break

    # 3. Drop unused universe levelParams on the final declaration if pred holds.
    kind, body = next(iter(cur.decls[-1].items()))
    if kind != "inductive" and body.get("levelParams"):
        used_params = cur.used_level_params(cur.decl_expr_roots(cur.decls[-1]))
        trimmed = [p for p in body["levelParams"] if int(p) in used_params]
        if len(trimmed) < len(body["levelParams"]):
            trial_decl = copy.deepcopy(cur.decls[-1])
            trial_decl[kind]["levelParams"] = trimmed
            trial_bytes = cur.serialize([*cur.decls[:-1], trial_decl])
            if pred(trial_bytes):
                cur = Export.parse(trial_bytes)

    return cur


def stub_preceding_axioms(export: Export, pred: Predicate) -> Export:
    """Replace preceding `thm`, `def` and `opaque` declarations with `axiom`s backward."""
    decls = list(export.decls)
    if len(decls) <= 1:
        return export
    idx = len(decls) - 2
    while idx >= 0:
        kind, body = next(iter(decls[idx].items()))
        if kind in ("thm", "def", "opaque"):
            unsafe = (
                bool(body.get("isUnsafe", False))
                if kind != "def"
                else body.get("safety") == "unsafe"
            )
            axiom = {
                "axiom": {
                    "isUnsafe": unsafe,
                    "levelParams": body["levelParams"],
                    "name": body["name"],
                    "type": body["type"],
                }
            }
            replaced = [*decls[:idx], axiom, *decls[idx + 1 :]]
            pruned = prune_unreachable(export, replaced)
            if pred(export.serialize(pruned)):
                decls = pruned
                idx = min(idx - 1, len(decls) - 2)
                continue
            if len(pruned) != len(replaced) and pred(export.serialize(replaced)):
                decls = replaced
        idx -= 1
    return Export.parse(export.serialize(decls))


def minimize_export(
    raw: bytes,
    predicate: Predicate,
    *,
    allow_axioms: bool = True,
) -> tuple[Export, bytes, int]:
    """Minimize `raw` while preserving `predicate`, returning `(export, bytes, evaluations)`."""
    cache: dict[bytes, bool] = {}
    evaluations = 0

    def pred(candidate: bytes) -> bool:
        nonlocal evaluations
        if candidate in cache:
            return cache[candidate]
        evaluations += 1
        ok = predicate(candidate)
        cache[candidate] = ok
        return ok

    if not pred(raw):
        raise ValueError("initial export does not satisfy the target expectations")

    cur = Export.parse(raw)
    cur_bytes = cur.serialize()
    if not pred(cur_bytes):
        raise ValueError(
            "re-serialized initial export no longer satisfies the target expectations"
        )
    cur = Export.parse(cur_bytes)

    # Pass 1: Binary search shortest declaration prefix.
    lo, hi = 1, len(cur.decls)
    while lo < hi:
        mid = (lo + hi) // 2
        if pred(cur.serialize(cur.decls[:mid])):
            hi = mid
        else:
            lo = mid + 1
    if lo < len(cur.decls):
        cur = Export.parse(cur.serialize(cur.decls[:lo]))

    # Pass 2..N: Fixed-point loop of target shrinking, reachability pruning, axiom stubbing and ddmin.
    for _ in range(3):
        before = cur.serialize()

        cur = shrink_target_decl(cur, pred)

        pruned = prune_unreachable(cur, cur.decls)
        if len(pruned) < len(cur.decls) and pred(cur.serialize(pruned)):
            cur = Export.parse(cur.serialize(pruned))

        if allow_axioms:
            cur = stub_preceding_axioms(cur, pred)

        reduced_decls = ddmin_declarations(cur, cur.decls, pred)
        if len(reduced_decls) < len(cur.decls):
            cur = Export.parse(cur.serialize(reduced_decls))

        after = cur.serialize()
        if len(after) >= len(before):
            break

    final_bytes = cur.serialize()
    return Export.parse(final_bytes), final_bytes, evaluations


def parse_pair(item: str, flag: str) -> tuple[str, str]:
    if "=" not in item:
        raise ValueError(f"expected CHECKER=VALUE for {flag}, got '{item}'")
    name, value = item.split("=", 1)
    if not name or not value:
        raise ValueError(f"expected non-empty CHECKER=VALUE for {flag}, got '{item}'")
    return name, value


def build_predicate(
    expects: Sequence[tuple[str, str]],
    contains: Sequence[tuple[str, str]],
    *,
    lean: Path | None,
    kernel: Path,
    release: Path | None,
    work: Path,
    timeout_ms: int,
) -> tuple[Predicate, Callable[[bytes], dict[str, CheckOutput]]]:
    if not expects:
        raise ValueError("at least one --expect CHECKER=VERDICT is required")
    specs: dict[str, CheckerSpec] = {}
    expected_verdicts: dict[str, str] = {}
    for name, verdict in expects:
        if verdict not in VERDICTS:
            valid = ", ".join(sorted(VERDICTS))
            raise ValueError(f"unknown verdict '{verdict}' (expected one of: {valid})")
        if name in expected_verdicts and expected_verdicts[name] != verdict:
            raise ValueError(f"conflicting --expect verdicts for '{name}'")
        expected_verdicts[name] = verdict
        specs[name] = resolve_checker(name, lean, kernel, release)

    required_text: dict[str, list[str]] = {}
    for name, snippet in contains:
        if name not in specs:
            specs[name] = resolve_checker(name, lean, kernel, release)
        required_text.setdefault(name, []).append(snippet)

    for spec in specs.values():
        if not spec.binary.is_file():
            raise ValueError(f"checker binary not found: {spec.binary}")

    timeout_s = timeout_ms / 1000.0
    ordered_names = list(specs.keys())

    def inspect_all(export: bytes) -> dict[str, CheckOutput]:
        return {
            name: run_checker(specs[name], export, work, timeout_s)
            for name in ordered_names
        }

    def predicate(export: bytes) -> bool:
        for name in ordered_names:
            res = run_checker(specs[name], export, work, timeout_s)
            if name in expected_verdicts and res.verdict != expected_verdicts[name]:
                return False
            for snippet in required_text.get(name, ()):
                if snippet not in res.output:
                    return False
        return True

    return predicate, inspect_all


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path, help="path to the .ndjson lead export")
    parser.add_argument(
        "--output", type=Path, required=True, help="path for minimized .ndjson"
    )
    parser.add_argument(
        "--expect",
        action="append",
        default=[],
        metavar="CHECKER=VERDICT",
        help="required checker verdict (repeatable, e.g. official=rejected)",
    )
    parser.add_argument(
        "--contains",
        action="append",
        default=[],
        metavar="CHECKER=TEXT",
        help="substring that CHECKER's output must contain (repeatable)",
    )
    lean_env = os.environ.get("LIBAFL_LLM_LEAN")
    release_env = os.environ.get("LIBAFL_LLM_RELEASE")
    kernel_env = os.environ.get("LIBAFL_LLM_KERNEL", "target/kernel")
    parser.add_argument(
        "--lean",
        type=Path,
        default=Path(lean_env) if lean_env else None,
        help="directory of the pinned Lean toolchain (default: $LIBAFL_LLM_LEAN)",
    )
    parser.add_argument(
        "--kernel",
        type=Path,
        default=Path(kernel_env),
        help="directory of built checkers (default: $LIBAFL_LLM_KERNEL or target/kernel)",
    )
    parser.add_argument(
        "--release",
        type=Path,
        default=Path(release_env) if release_env else None,
        help="directory of the comparison Lean release (default: $LIBAFL_LLM_RELEASE)",
    )
    parser.add_argument(
        "--timeout-ms",
        type=int,
        default=5000,
        help="deadline per checker run in milliseconds (default: %(default)s)",
    )
    parser.add_argument(
        "--no-axioms",
        action="store_true",
        help="do not stub preceding definitions or theorems to axioms",
    )
    args = parser.parse_args(argv)
    if args.timeout_ms <= 0:
        parser.error("--timeout-ms must be positive")

    try:
        raw = args.input.read_bytes()
        original = Export.parse(raw)
        expects = [parse_pair(item, "--expect") for item in args.expect]
        contains = [parse_pair(item, "--contains") for item in args.contains]
        verified_only = all(
            name in ("con-leche", "con-ron") and verdict in ("accepted", "rejected")
            for name, verdict in expects
        )
        allow_axioms = not args.no_axioms and not verified_only

        with tempfile.TemporaryDirectory() as scratch:
            work = Path(scratch)
            predicate, inspect_all = build_predicate(
                expects,
                contains,
                lean=args.lean,
                kernel=args.kernel,
                release=args.release,
                work=work,
                timeout_ms=args.timeout_ms,
            )
            if not predicate(raw):
                observed = {k: v.verdict for k, v in inspect_all(raw).items()}
                raise ValueError(
                    f"initial export failed expectations; observed verdicts: {observed}"
                )
            minimized, final_bytes, evaluations = minimize_export(
                raw, predicate, allow_axioms=allow_axioms
            )
    except (OSError, ValueError) as error:
        parser.error(str(error))

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(final_bytes)
    report = {
        "bytes_before": len(raw),
        "bytes_after": len(final_bytes),
        "declarations_before": len(original.decls),
        "declarations_after": len(minimized.decls),
        "exprs_before": len(original.exprs),
        "exprs_after": len(minimized.exprs),
        "evaluations": evaluations,
        "witness": minimized.pretty_decls(),
    }
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

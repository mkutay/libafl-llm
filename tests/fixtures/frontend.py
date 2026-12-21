"""In-memory substitutes for Lean elaboration in the Rust integration tests."""

import json
import sys
from pathlib import Path


def sites(requests):
    with Path("parent.ndjson").open() as parent:
        rows = [json.loads(line) for line in parent]
    exprs = {r["ie"]: r for r in rows if "ie" in r}
    names = {r["in"]: r["str"]["str"] for r in rows if "in" in r and "str" in r}
    params = {r["il"]: names[r["param"]] for r in rows if "param" in r}
    values = {
        r[k]["name"]: r[k]["value"]
        for r in rows
        for k in ("def", "thm", "opaque")
        if k in r
    }
    assert len(requests) <= 512
    prop = ["zero", "sort"]
    ty = ["zero", "succ", "sort"]
    var = {"bvar": 0}
    lam = {"lam": "default"}
    beta = ty + [var, lam] + prop + ["app"]

    def respond(req):
        root = values[req["target"]]
        assert req["expected"] in exprs
        if "sort" in exprs[root] or "const" in exprs[root]:
            assert req["original"] == root
        text = req["reply"]
        if text is None:
            row = exprs[req["original"]]
            if "bvar" in row:
                node = [{"bvar": row["bvar"]}]
                rhs = "x" + str(len(req["binders"]) - row["bvar"])
            elif row.get("sort") == 0:
                node, rhs = prop, "Prop"
            elif row.get("sort") in params:
                name = params[row["sort"]]
                node, rhs = [{"param": [{"Str": name}]}, "sort"], "Sort " + name
            else:
                return {"error": "unavailable site"}
            if "simplified" in rows[0]["meta"]:
                node = ty
            if "outOfScope" in rows[0]["meta"] and rhs == "x1":
                node = [{"const": [[{"Str": "PProd"}, {"Str": "fst"}], 0]}]
            return {"term": node, "original": rhs, "context": "#check (Type)\n\n"}
        if text == "fail frontend":
            raise SystemExit(1)
        if text == "List.nil":
            return {"error": "Unknown identifier `List.nil`"}
        # The trivial floor's wrapper of `Prop` reads as a beta redex, so that the
        # stub checkers accept it and it reaches region 2.
        fixtures = {
            "Prop": prop,
            "let y := (Prop); @y": beta,
            "let x : Type := Prop; x": ty + prop + [var, {"let": False}],
            "(fun (x : Type) => x) Prop": beta,
            "(fun (y : Type) => y) Prop": beta,
            "(fun (x : Type) => (fun (y : Type) => y) x) Prop": ty
            + ty
            + [var, lam, var, "app", lam]
            + prop
            + ["app"],
        }
        return (
            {"term": fixtures[text]} if text in fixtures else {"error": "invalid term"}
        )

    return [respond(req) for req in requests]


directory = Path(__file__).parent
exports = json.loads((directory / "exports.json").read_text())
with (directory / "starts").open("a") as starts:
    print("worker", file=starts)

for line in sys.stdin:
    query = json.loads(line)
    if "source" in query:
        source = query["source"]
        text = source["text"]
        if text not in exports:
            answer = {"error": "invalid source"}
        else:
            Path("seed.ndjson").write_text(exports[text])
            answer = {
                "roots": [[], *[[{"Str": n}] for n in ("first", "second", "constant")]]
            }
    else:
        answer = {"results": sites(query["sites"])}
    print(json.dumps(answer), flush=True)

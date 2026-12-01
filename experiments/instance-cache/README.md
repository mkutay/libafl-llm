# Instance-cache fixture

This directory contains only inputs for the current Rust experiment. Generated candidates and results belong under the ignored `runs/` directory.

- `plan.json` pins Lean and defines a retained prefix/suffix with eight alternative bodies for `specimen`.
- `controls.json` lists control ids, predicted process outcomes and cache-event counts.
- `controls/<id>.lean` contains the complete source for each inference control.

The catalog is adapted from Lean's [`tc_cache_trace.lean`](https://github.com/leanprover/lean4/blob/611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9/tests/elab/tc_cache_trace.lean). It retains an empty class, a global `Nat` instance and a priming query. Only the final declaration body changes. Traces include the common prefix.

## Catalog observations on the pinned toolchain

| Choice | Outcome | New queries | Cache hits |
|---|---|---:|---:|
| `global_again` | Zero exit | 1 | 1 |
| `bypass` | Zero exit | 1 | 0 |
| `two_queries` | Zero exit | 2 | 1 |
| `local_nat` | Zero exit | 2 | 0 |
| `identity_type` | Diagnostic rejection | 2 | 0 |
| `missing_bool` | Diagnostic rejection | 2 | 0 |
| `local_bool` | Zero exit | 2 | 0 |
| `zero_instance_size` | Diagnostic rejection | 2 | 0 |

These are fixed example observations, not mutation acceptance-rate estimates. The live feedback never uses this table to decide admission. Calibration checks the baseline; each run records observed outcomes for all choices.

## Inference controls

| Control | Purpose | Predicted outcome | New / cached |
|---|---|---|---|
| `direct` | Infer the global `CacheProbe Nat` instance | Zero exit | 1 / 1 |
| `identity_target` | Request `CacheProbe (id Nat)` directly | Diagnostic rejection | 2 / 0 |
| `identity_with_explicit_source_type` | Annotate inference as `CacheProbe Nat` inside the wrapped target | Zero exit | 1 / 1 |
| `abbrev_alias` | Use a reducible alias for `Nat` | Zero exit | 2 / 0 |
| `def_alias` | Use an ordinary definition alias for `Nat` | Diagnostic rejection | 2 / 0 |

The first two repeat catalog sources exactly; only three control sources add new programs. The alias controls change the retained environment. They probe instance-synthesis behavior and do not compare LLM prompt treatments. The results agree with Lean's documented [instance-synthesis reducibility rules](https://lean-lang.org/doc/reference/latest/Type-Classes/Instance-Synthesis/).

## Running and editing

From the repository root:

```sh
cargo run --locked -- experiment --lean /absolute/path/to/lean --output-dir runs/cache-pilot
cargo run --locked -- analyze --input-dir runs/cache-pilot
```

Defaults are embedded at build time. Pass `--fixtures experiments/instance-cache` to read edits at runtime, or point to another directory with the same structure. Control ids must be unique ASCII letters/digits/underscores/hyphens and name a corresponding Lean file. Edit predictions in `controls.json` explicitly; a mismatch produces a report and a failing CLI status.

The experiment always runs seeds 1, 1 and 2 and exhausts the supplied catalog. A full default run has 41 evaluations across main, calibration, consistency and control phases, with **13 unique source files** across those phases. It invokes no model. `analyze` recomputes source counts and verifies archived bytes without the original fixture directory.

Four offline policies are compared: acceptance-only, event presence, count-feature union (the implemented rule) and joint bucket profiles. For the default eight choices, the current union retains two inputs for all 5,040 possible replacement orders and never admits `bypass`; each of six possible additional representatives is admitted in 840 orders. This is a combinatorial analysis of fixed observations, not new target executions or sampling probabilities.

The fixed catalog is sampled without replacement regardless of its parent. It cannot demonstrate that corpus feedback improves adaptive search. Future generated mutations and meaningful target instrumentation must be evaluated separately.

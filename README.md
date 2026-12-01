# Local mutation for differential Lean kernel testing

This Rust project tests Lean kernel implementations using local mutations of exported core terms. Kernel Arena supplies the initial inputs. Each candidate is checked as identical bytes by official Lean, pinned Nanoda and con-leche through LibAFL's command executor.

The research question is whether local type and dependency context improves the effectiveness and cost of LLM mutation. The current implementation is a deterministic structured baseline: acquisition, calibration, scoped edits, checker evaluation and selected Nanoda coverage. Model mutation and adaptive coverage-guided corpus admission remain future work.

## Build and test

Requires Rust 1.93.1 or newer and Unix. Tested on macOS arm64 with Rust 1.98.1. LibAFL and LibAFL Bolts 0.16.1 are pinned directly to upstream revision `8cff4abf9e17ecde46365043b1c6ff2395771fbf`; sibling source checkouts and private research files are unnecessary.

```sh
cargo build --locked
cargo test --locked
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
```

The first build needs dependency access; add `--offline` when cached. Tests use local synthetic archives and process fixtures, without Lean, LLVM, Python or a model.

## Acquire Arena parents

The [Arena guide](experiments/arena/README.md) documents provenance, conservative seed selection, controls and the complete calibration/mutation workflow.

```sh
cargo run --locked -- arena fetch --output-dir runs/arena
cargo run --locked -- arena seeds \
  --input-dir runs/arena --group tutorial --output runs/arena/tutorial-seeds.json
cargo run --locked -- arena verify --input-dir runs/arena
```

`fetch` requires HTTPS-capable `curl` and downloads results metadata, the published export bundle and Arena source at the metadata's exact Git revision. Add `--revision FULL_GIT_SHA` to require a snapshot. Keep those original artifacts for offline `arena import`. Downloaded scripts are never executed.

The 1 December 2026 snapshot at `e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b` provided 242 verified exports: 140 expected accepted, 98 expected rejected and four unspecified cases. All 278 catalog rows are accounted for; ten large and 26 undistributed inputs are unavailable. The conservative axiom-free, format-3.1.0 pool has 122 candidate parents, including 90 tutorial cases. Upstream expectations apply only to original bytes. Readiness requires local calibration under the selected checker settings.

## Calibrate and mutate

Install Lean **4.36.0**, revision `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`, with `leanchecker` and `con-leche` in the same `bin/` directory. Build the [Nanoda adapter](experiments/kernel-pilot/nanoda-adapter/Cargo.toml), pinned to `7aa17cf6d5aca6a298db935f5a317076db2d1e25`, following the [toolchain guide](experiments/kernel-pilot/README.md#toolchain). Use an instrumented adapter and matching Rust LLVM tools for coverage.

```sh
cargo run --locked -- arena check \
  --input-dir runs/arena --selection runs/arena/tutorial-seeds.json \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/kernel-pilot/nanoda-adapter/target-coverage/release/nanoda-probe \
  --output-dir runs/arena-calibrated --repeats 2 --timeout-ms 10000 --profiles true

cargo run --locked -- arena mutation-plan \
  --baseline runs/arena-calibrated --max-sites 12 --output runs/arena-local-plan.json

cargo run --locked -- arena mutate \
  --baseline runs/arena-calibrated --plan runs/arena-local-plan.json \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/kernel-pilot/nanoda-adapter/target-coverage/release/nanoda-probe \
  --output-dir runs/arena-mutated --repeats 2 --timeout-ms 10000 --profiles true
```

Run directories and proposal files must be new. Calibration verifies the selection and adds six original negative controls plus a malformed-body control. Every checker runs in a fresh process. Unknown mutation verdicts remain unpredicted; a refused mutant is not retrospectively assigned a successful negative prediction.

The planner selects at most one typed path per accepted parent: explicit let values first, otherwise deep lambda bodies paired with the declaration's forall type. It tries beta/let wrappers and up to two in-scope variable replacements. The final declaration type, dependencies and existing expression indices remain fixed; new interned nodes and copied ancestors preserve the original prefix. Arbitrary internal application/motive types are not inferred. This is a finite batch, with no model requests or adaptive fuzzer loop.

The completed tutorial calibration accepted all 90 parents across the three checkers and matched all controls in 582 processes. A twelve-parent follow-up tested 46 distinct mutants: all 24 wrappers were accepted, while all 22 variable substitutions were refused consistently. Including rechecked parents/controls, that phase used 390 processes. These calibration results establish this input domain and harness; they do not establish a superior mutation method or a discovered defect.

## Measure and replay

```sh
cargo run --locked -- kernel-coverage \
  --input-dir runs/arena-mutated \
  --llvm-bin /absolute/path/to/matching/rust/llvm-tools/bin \
  --output-dir runs/arena-coverage

cargo run --locked -- arena analyze --input-dir runs/arena-calibrated
cargo run --locked -- arena analyze --input-dir runs/arena-mutated
cargo run --locked -- kernel-coverage-analyze \
  --input-dir runs/arena-mutated --coverage-dir runs/arena-coverage
```

Coverage conversion uses saved, hash-bound Nanoda profiles and launches no checkers. It measures LLVM kind-0 code regions in `tc.rs`, `inductive.rs` and `quot.rs`, excluding parsing, adapter code and other helpers. The baseline is the common original-parent/control union. Accepted and refused unions use actual Nanoda outcomes. This is partial Nanoda implementation coverage; official-kernel and branch coverage are not measured.

In the completed 130-profile follow-up, the common baseline reached 3,668 of 5,887 selected regions. Accepted wrappers added zero regions beyond it; refused substitutions added 88, bringing the union to 3,756. Reached sets and exact counts repeated, and the parser control reached zero. Per-parent gains can already occur elsewhere in the common corpus; acceptance does not guarantee preserved execution.

Offline analysis needs neither checker binaries nor LLVM tools. It validates input, configuration, observation and profile hashes; mutation analysis also regenerates each scoped edit. Missing, changed, duplicate or extra evidence fails verification. The separate coverage report is required for a coverage claim; verdict reports retain `native_coverage_measured: false`.

## Fixed checker calibration

The separate [kernel pilot](experiments/kernel-pilot/README.md) compiles and exports seven small source declarations, then applies deterministic preserving and deliberately invalid core edits. Source compilation prepares seeds; mutations are tested after export. With depth 8 and two repeats, it has 68 case opportunities, 61 distinct exports and 408 checker processes.

```sh
cargo run --locked -- kernel-pilot \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/kernel-pilot/nanoda-adapter/target-coverage/release/nanoda-probe \
  --output-dir runs/kernel-calibrated --profiles true
cargo run --locked -- kernel-analyze --input-dir runs/kernel-calibrated
```

The same coverage commands support these fixed-pilot archives. All seven declarations are retained per case, so background checking can mask the contribution of an individual edit.

## Outcome interpretation and limits

Acceptance requires both the expected exit status and checker-specific acceptance evidence. Explicit rejection, Nanoda checking-stage panic, parsing/setup failure, unsupported input, signal, timeout and runner error remain separate. Nanoda uses assertions for invalid judgments; a panic alone does not establish a defect. Disagreements require identical-input replay, assumption checks, minimization and attribution. Agreement is not a proof of soundness.

`checks_passed` covers integrity, calibration predictions, operational failures, profile completeness when requested and repeated verdicts. Inspect disagreement and triage fields separately. Every case and attempted mutation remains in the archive, including rejected, unchanged and duplicate dispositions.

Checking defaults to two repeats and a 10-second deadline on the direct child. Output capture is file-backed, avoiding pipe-buffer deadlock. Output size and descendant lifetimes remain unbounded; Nanoda's 32 MiB thread stack is not a total-memory cap. No campaign throughput or official-kernel coverage claim follows from the current measurements.

## Development scope

Next establish richer typed internal edits and discriminating controls in a small conversion/recursor family. Then compare structured mutation with fixed-site model mutation under minimal and additional context, recording all requests, failures, duplicates, costs and coverage beyond one frozen common corpus. Avoid treating input size or simple rejection as a sufficient measure of testing value.

The repository's active workflows target kernel checking. The initial commit `d355bc3` preserves earlier exploratory workflows; their generated runs remain outside version control. No private historical archive is required to build or use the current commands.

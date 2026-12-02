# Local and context-aware LLM fuzzing of the Lean kernel

This Rust/LibAFL project investigates whether local types, binder scopes and dependencies help an LLM mutate existing Lean core terms for kernel testing. [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena) supplies the initial exported environments. The actual Lean kernel (`leanchecker`), Nanoda and con-leche check identical bytes; Ollama serves Gemma 4 locally.

The repository contains unpacked Arena exports and source, calibration, a structured mutation baseline, a bounded LLM mutation workflow and selected Nanoda coverage. It is self-contained and does not require any parent-directory files or sibling checkouts. This is a finite batch workflow; adaptive coverage-guided corpus admission is not implemented.

## Setup

Install Rust 1.93.1 or newer on Unix. The Arena downloader uses [uv](https://docs.astral.sh/uv/) and Python 3.9 or newer. The first Rust build needs access to the pinned dependencies; use `--offline` after they are cached.

```sh
cargo build --locked
cargo test --locked
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
```

Install Lean **4.36.0** revision `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`, with `leanchecker` and `con-leche` beside `lean`. Build the [Nanoda adapter](experiments/nanoda-adapter/README.md#toolchain), pinned to `7aa17cf6d5aca6a298db935f5a317076db2d1e25`. For model mutation, install [Ollama](https://ollama.com/) and run:

```sh
ollama serve  # in another terminal, only if the service is not already running
ollama pull gemma4:12b-it-q4_K_M
```

## Run a kernel study

Run from this repository root. The unpacked Arena corpus is already in `experiments/arena/corpus/`; no download or import is required. All output paths below must be new.

```sh
mkdir -p runs
cargo run --locked -- arena verify --input-dir experiments/arena/corpus
cargo run --locked -- arena seeds \
  --input-dir experiments/arena/corpus --group tutorial --output runs/tutorial-seeds.json
cargo run --locked -- arena check \
  --input-dir experiments/arena/corpus --selection runs/tutorial-seeds.json \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/nanoda-adapter/target/release/nanoda-probe \
  --output-dir runs/calibration --repeats 2 --timeout-ms 10000 --profiles false

cargo run --locked -- arena model-plan \
  --baseline runs/calibration --max-sites 2 --seeds 1 --output runs/model-plan.json
cargo run --locked -- arena model-sample \
  --baseline runs/calibration --plan runs/model-plan.json --output-dir runs/model-samples
cargo run --locked -- arena model-check \
  --baseline runs/calibration --plan runs/model-plan.json --samples runs/model-samples \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/nanoda-adapter/target/release/nanoda-probe \
  --output-dir runs/model-checked --repeats 2 --timeout-ms 10000 --profiles false
cargo run --locked -- arena analyze --input-dir runs/model-checked
```

The example freezes four model requests: two sites, one seed, and minimal and typed context arms. It samples the local model only in `model-sample`. The plan stores exact prompts, site paths, sampling parameters and response schema; the sample archive records the model digest, all replies and failures. Checking replays valid scoped edits, records duplicates and other dispositions, rechecks the selected parents and controls, and runs all three checkers. Unknown mutant verdicts remain unknown until observed. No model is needed for offline analysis.

The [Arena guide](experiments/arena/README.md) explains the corpus, its Python downloader, the structured baseline, model representation and assumptions. The [Nanoda guide](experiments/nanoda-adapter/README.md) covers instrumented builds and coverage. Run `cargo run -- --help` for all commands.

## Interpreting results

An accepted edit is not automatically effective; rejected edits may exercise useful checking paths. The supported model grammar and site walker are deliberately narrow and do not infer arbitrary internal Lean types. Freeze a study design and common parent/control corpus before comparing context conditions or methods.

Nanoda checking panics, semantic rejection, parser failures, unsupported inputs, signals and timeouts are separate observations. A panic or checker disagreement needs attribution; agreement does not prove soundness. The coverage workflow measures selected LLVM regions in three Nanoda checking files, not branch coverage or official Lean kernel coverage. Two repeats and a 10-second direct-child deadline are the defaults; output size and descendant lifetimes are not bounded.

Tests live under `tests/`: integration tests exercise the public commands and `tests/unit/` holds private invariant tests included by their corresponding modules. They use local inputs and stubs, so the test suite needs neither Lean nor Ollama.

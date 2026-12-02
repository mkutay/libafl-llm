# Arena corpus and kernel mutations

Run commands from the repository root. The [main README](../../README.md) gives a complete first run; this guide describes the data and the two mutation paths.

## Corpus and acquisition

The unpacked [corpus](corpus/) is already available: `inputs/` contains 242 exact exports and `source/` contains the Arena source at revision `e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b`. `results.json`, `corpus.json` and `seeds.json` preserve the original labels, metadata, hashes, source inventory and seed policy. Arena's Apache 2.0 license is in `corpus/source/LICENSE`. No archives are needed to use these files.

```sh
mkdir -p runs
cargo run --locked -- arena verify --input-dir experiments/arena/corpus
cargo run --locked -- arena seeds --input-dir experiments/arena/corpus \
  --group tutorial --output runs/tutorial-seeds.json
```

Verification compares the unpacked source and input inventories with the saved manifest, rechecks export hashes and sizes against the original metadata, and regenerates the conservative seed policy. The original metadata is hash-bound by the manifest; the discarded download archives cannot be independently rechecked. The inventory and metadata are not an external signature.

To obtain a new copy, use the [uv](https://docs.astral.sh/uv/) project. The downloader itself uses only the Python standard library:

```sh
uv run --locked --project experiments/arena python experiments/arena/download.py \
  --output runs/arena-refresh
```

It downloads the current Arena results, export bundle and matching source into memory, validates archive paths, export hashes and labels, then writes unpacked files and provenance. It never runs upstream scripts or saves the downloaded archives. The output directory must be new. Pass `--revision FULL_GIT_SHA` to reject an unexpected revision, and optionally `--base-url HTTPS_DIRECTORY` for a compatible distribution. A live site may no longer provide an older snapshot.

For Python development, run the locked Ruff and ty tools from this directory:

```sh
cd experiments/arena
uv sync --locked
uv run --locked ruff check .
uv run --locked ruff format --check .
uv run --locked ty check
```

Use `uv run --locked ruff format .` to format the code. The tools exclude the vendored `corpus/` tree.

Zed uses ty and Ruff for this directory. If necessary, select its `.venv` with Zed's Python toolchain picker after running `uv sync --locked`.

The corpus accounts for 278 catalog rows, including 36 unavailable exports. Its format-3.1.0, axiom-free pool has 122 candidate parents, including 90 tutorials. This syntactic selection is not a complete assumption analysis; original labels apply only to original bytes.

Calibrate the chosen inputs using the command in the main README. The tutorial selection adds six axiom-free original negatives and a malformed-body control. With 90 seeds, three checkers and two repeats it runs 582 checker processes. It stores inputs, options, binary hashes and observations. Parents qualify for mutation only when accepted by all three checkers in every repeat and the calibration passes.

Use Lean **4.36.0** revision `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`, Nanoda `7aa17cf6d5aca6a298db935f5a317076db2d1e25`, and con-leche from that Lean distribution. Nanoda uses one thread, a 32 MiB worker stack, natural/string extensions and no permitted axioms; con-leche uses `--verified --jobs=1`. Two repeats and a 10-second direct-child deadline are the defaults. `--profiles false` supports an ordinary adapter; profiled studies require the [instrumented build](../nanoda-adapter/README.md#toolchain). Output size and descendant lifetimes are not bounded.

## Structured baseline

```sh
cargo run --locked -- arena mutation-plan --baseline runs/calibration \
  --max-sites 12 --output runs/structured-plan.json
cargo run --locked -- arena mutate --baseline runs/calibration \
  --plan runs/structured-plan.json \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/nanoda-adapter/target/release/nanoda-probe \
  --output-dir runs/structured --profiles false
```

Planning freezes one supported site per selected accepted parent. It prefers explicit let values, then deeper leading lambda bodies paired with the declaration's forall type. It does not infer arbitrary internal application, motive or branch types. It proposes beta and let identity wrappers and up to two in-scope variable replacements. Wrapper acceptance is predicted; variable outcomes are unknown. Replaying regenerates every edit from its parent. Parents and controls are rechecked alongside mutants.

## LLM mutations

The main README shows `arena model-plan`, `model-sample` and `model-check`. Defaults are Gemma `gemma4:12b-it-q4_K_M`, three sites and one paired seed per site; `--max-sites`, `--seeds`, `--model` and `--request-timeout-seconds` are fixed in the plan. Odd/even seed ordering alternates which of the two context conditions is sent first. Both arms have the same site and response grammar. The typed arm adds the expected type, binder types and available dependency types as bounded Lean export tables; explicit `truncated` flags indicate omitted rows. Binder types are expressed at their introduction, before the binder itself enters scope.

The response schema allows `{"original":true}`, `{"bvar":0}`, `{"app":[EXPR,EXPR]}`, `{"beta":EXPR}` and `{"let":EXPR}`, with at most two operators around leaves. Variables must be in scope. Beta and let wrap an expression using the site's expected type; the kernel still decides whether a candidate type-checks. The schema and prompt are frozen per request and validation is repeated locally. No arbitrary new constants or binders are admitted. Dependency context contains at most 12 referenced declarations' types, not their full definitions. Inspect saved prompt sizes and Ollama token counts for possible context-window truncation before interpreting a study.

Sampling contacts only the local Ollama API. It records the exact request, model digest and version, raw response, timings and transport errors. The journal is updated before and after each request; an interrupted or changed archive is refused by checking. A failed, truncated, malformed, out-of-scope, unchanged or duplicate reply stays in the attempt ledger. Duplicates point to the first corresponding case. Each candidate starts from the original parent; only the final declaration value changes, with new nodes appended and ancestors reconstructed without changing existing nodes. Model mutants have null expected outcomes.

The checker study embeds the request and disposition ledger and verifies each model edit against its parent and raw reply during offline `arena analyze`. A run with no usable mutations still records every request and checks its parents and controls. This is a bounded development workflow, not an adaptive LibAFL campaign or evidence that one prompt is superior.

## Coverage and outcome interpretation

Use at least two profiled repeats and follow the [coverage guide](../nanoda-adapter/README.md#selected-implementation-coverage):

```sh
cargo run --locked -- kernel-coverage --input-dir runs/model-checked \
  --llvm-bin /absolute/path/to/rust/llvm-tools/bin --output-dir runs/model-coverage
cargo run --locked -- kernel-coverage-analyze \
  --input-dir runs/model-checked --coverage-dir runs/model-coverage
```

This measures selected LLVM kind-0 regions in Nanoda's `tc.rs`, `inductive.rs` and `quot.rs`, not branch or official-kernel coverage. Compare accepted and refused unions separately against the same original-parent/control baseline. Coverage analyzes full environments, so it is not exclusively attributable to the edited declaration.

The verdict report separates acceptance, explicit rejection, parsing/setup failure, unsupported input, Nanoda checking panic, signal, timeout and runner error. `checks_passed` covers integrity, calibration, repeatability and operational completeness; inspect disagreement and triage fields separately. Invalid judgments can trigger Nanoda assertions. Agreement is not proof of soundness, and a panic or disagreement requires replay and attribution before any defect claim.

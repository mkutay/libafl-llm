# libafl-llm

`libafl-llm` fuzzes the official [Lean 4](https://lean-lang.org/) kernel with a local language model ([Gemma 4](https://ollama.com/library/gemma4) for now) using Rust on [LibAFL](https://github.com/AFLplusplus/LibAFL). It takes a declaration the kernel accepts, picks one small subterm and asks the model to rewrite it. The model can be shown the subterm's local context which includes its expected type, the binders in scope, and the types of the constants it uses. Every new mutant is checked by the official kernel and by two independent checkers, [Nanoda](https://github.com/ammkrn/nanoda_lib) and [con-leche](https://github.com/leanprover/con-leche), while the official kernel's code coverage is measured.

The starting declarations come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena), see: [`arena/`](arena/README.md).

## Why

The kernel is the core of Lean, so a bug in it could "verify" a false theorem. Its input is a fully elaborated term and most changes to such a term are ill-typed. Instead, editing one local subterm keeps the rest of a valid declaration intact, and an LLM may write terms that fit where they go.

The research question is whether local context makes the model's mutations more effective per unit of inference cost than less context or mechanical mutation. To answer it, four _arms_ answer the same requests on the same seeds, sites and budget, and differ only in how they write the replacement:

| Arm          | Replacement written by                                                                                                             | Model sees                                                                                   |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| `random`     | a random term built from the original subterm, bound variables and declared constants, joined by application and identity wrappers | nothing                                                                                      |
| `structured` | a mechanical edit for the request's intent                                                                                         | nothing                                                                                      |
| `minimal`    | Gemma 4                                                                                                                            | the original subterm                                                                         |
| `typed`      | Gemma 4                                                                                                                            | the original subterm, its expected type, the binders in scope and the types of its constants |

Each request also carries an _intent_, which says what the edit is for and how it is measured:

| Intent     | Edit                                            | Measured by                            | `structured` edits                                                                                   |
| ---------- | ----------------------------------------------- | -------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `same`     | the same value by a route the kernel must check | new regions from accepted runs         | identity application or `let`, eta, delta, structure eta, a numeral as `Nat.succ`/`Nat.zero` or back |
| `near`     | a nearly equal value                            | new checking regions                   | one variable, constant, sort or literal swapped for another of its kind                              |
| `boundary` | a value at a typing rule's boundary             | new checking regions and verdicts      | one universe level rewritten: an equal form, its successor, `imax l 0` or another parameter          |
| `cost`     | a value that costs more to check                | kernel work, checker time and timeouts | 16, 64 or 256 nested identity applications or `let`s                                                 |

## How it works

1. **Calibrate.** Every Arena seed in the chosen group is checked by all three checkers.
2. **Pick a site.** For the next corpus entry, the walker lists its _sites_: subterms of the value whose type is known from an annotation, a visible function domain or inference. A site is a path from the value, the binders in scope and the expected type.
3. **Request.** The request takes one site uniformly, an intent and a request seed.
4. **Replace.** The arm writes a term. Prompts print terms in a Lean-like notation, and the model replies with JSON `{"replacement": "<term>"}` in the same notation.
5. **Edit.** The reply must parse and use only variables, constants, and universes in scope. Its rows are appended and the path to the site is copied, so rows shared elsewhere stay unchanged. A reply that fails to parse, is out of scope, equals the original up to binder names or repeats an earlier mutant is recorded but not checked.
6. **Check.** The official kernel, Nanoda and con-leche check identical bytes. The kernel's profile gives the code regions the run reached and how often each ran.
7. **Record.** Each request is one line of `attempts.jsonl`. A disagreement on acceptance, a timeout, a signal, a parse panic or an unexplained outcome is a _lead_ and is checked twice more at the end.

### Measures

- **New regions from accepted runs**, the primary measure: kernel code regions that no seed reached and that a mutant accepted by the official kernel did. It rewards edits that stay valid but take the kernel down another path.
- **New checking regions**: new regions reached by any completed run, accepted or not, excluding code that only builds or catches a kernel exception. It also rewards near misses that the kernel checks deeply before rejecting.
- **Kernel work**: the sum of every kernel region's execution count in a run. Unlike checker time, which is also recorded, it is deterministic.

A region is a span of C++ under `src/kernel/` in the Lean code

## Setup

Run the setup commands from the directory containing `libafl-llm/`. You need Rust 1.93.1 or newer, Clang and the usual Lean build dependencies. [Lean build requirements](https://github.com/mkutay/lean4/blob/ecf6e526fbab154bce752432c3d71a80f757bacf/doc/make/index.md)

1. Check out the pinned Lean 4.36.0 fork revision before building it with `KERNEL_COVERAGE=ON`.

    ```sh
    git clone --branch kernel-coverage https://github.com/mkutay/lean4 &&
      git -C lean4 checkout --detach ecf6e526fbab154bce752432c3d71a80f757bacf &&
      cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON \
        -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ &&
      cmake --build lean4/build/release --parallel 8
    ```

2. Install Nanoda's `nanoda_bin` at Arena's pinned revision `7aa17cf6d5ac` into `nanoda/bin`. The runner checks for version `0.4.33` before calibration. Lean 4.36.0 bundles `0.4.17`, which predates the configurable worker stack. `cargo install --list --root nanoda` shows the installed Git source.

    ```sh
    cargo install --locked --git https://github.com/ammkrn/nanoda_lib \
      --rev 7aa17cf6d5aca6a298db935f5a317076db2d1e25 \
      --root nanoda --bin nanoda_bin nanoda_lib
    ```

3. Extract the Lean 4.36.0 release for your platform and use its `bin/con-leche` at revision `b46cb0e6138d`. If you already built that revision in the coverage tree, you can use `lean4/build/release/stage1/bin/con-leche`. The runner selects verified mode with one worker. [Lean 4.36.0 release](https://github.com/leanprover/lean4/releases/tag/v4.36.0)

    With Elan, install the release and print the path to its binary. [Elan toolchain commands](https://lean-lang.org/doc/reference/latest/Build-Tools-and-Distribution/Managing-Toolchains-with-Elan/)

    ```sh
    elan toolchain install leanprover/lean4:v4.36.0
    ELAN_TOOLCHAIN=leanprover/lean4:v4.36.0 elan which con-leche
    ```

4. Build this crate from `libafl-llm/` with `cargo build --release --locked`.
5. For the model arms, install Ollama, run `ollama pull gemma4:12b-it-q4_K_M` and keep `ollama serve` running.

## Run

Run from `libafl-llm/` and set `con_leche` to the executable from step 3. Set `llvm_bin` to the directory containing `llvm-profdata` and `llvm-cov` from the Clang installation used to build Lean. With Apple Clang, use `llvm_bin=$(dirname "$(xcrun --find llvm-cov)")`. On Linux, use `llvm_bin=$(llvm-config --bindir)` with the matching installation's `llvm-config`.

```sh
con_leche=../lean-4.36.0-darwin_aarch64/bin/con-leche
cargo run --release --locked -- fuzz --arm typed \
  --lean ../lean4/build/release/stage1/bin/lean \
  --nanoda ../nanoda/bin/nanoda_bin \
  --con-leche "$con_leche" \
  --llvm "$llvm_bin" \
  --output runs/typed --requests 100
```

`cargo run -- fuzz --help` lists the options and defaults. `--group` selects Arena seeds by name prefix (default `tutorial/`). `--intents` is the list requests draw from uniformly, so repeating an intent weights it (`same,near,near,boundary,cost`).

To compare arms, give them the same `--group`, `--seed`, `--intents` and `--requests`, and `--grow false`. The corpus then stays fixed and every arm gets the same parents, sites, intents and request seeds. Each model request uses its request seed, a JSON schema for the reply, temperature 0.7, top-p 0.9, an 8,192-token context and at most 512 output tokens.

## Output

`--output` must be a new directory. It receives:

- `run.json` records the configuration, model digest and sampling options, checker arguments and settings, and SHA-256 hashes of the checker binaries, kernel library and both LLVM tools. Each checker's entry includes its reported version where available and an `expected_revision` from the setup instructions.
- `calibration.json`: verdicts and coverage for every seed and control.
- `attempts.jsonl`: one line per request: parent, site, intent, prompt, reply, tokens, replacement, disposition (`failed`, `invalid`, `out_of_scope`, `unchanged`, `duplicate` or `checked`), verdicts and coverage.
- `regions.json`: the kernel's code regions (file, function, span), which coverage indexes.
- `inputs/` and `prompts/`: every checked export and every prompt, named by SHA-256.
- `leads.json`: the leads with their two repeat checks.
- `summary.json`: totals for the run and for each intent: dispositions, verdicts, kernel errors, the measures above, tokens and time, plus the run's leads and final corpus size.

## Limits

- **Sites.** Only the value of the last definition, theorem or opaque constant is edited. Types come from annotations, visible function domains and partial inference that never unfolds definitions, so some subterms have no site. A walk takes at most 128 sites.
- **Edits.** `structured` edits use the visible type and do not reduce it. Edits that rewrite a subterm's inside copy it, so they apply only to subterms of at most 16,384 nodes. A request with no applicable edit is `unchanged`. `random` ignores types and puts at most two operators above any leaf.
- **Model.** The prompt does not list the environment's constants, so the model knows only those in the subterm and, for `typed`, its context. Binder names are dropped, as the kernel ignores them.
- **Coverage.** Only the official kernel is measured, not Nanoda or con-leche. Regions include kernel code called by the export parser, not only by checking. A rejected run's coverage ends at the rejected declaration, so error printing is excluded. A run stopped at its deadline leaves no complete profile, so it neither adds regions nor admits an export.
- **Processes.** Each checker process has a deadline (10 s by default, `--timeout-ms`). Output size and descendant processes are not bounded.
- **Verdicts.** Acceptance, typed rejection, parse error, unsupported input, Nanoda panic (how Nanoda refuses an ill-typed term), signal, timeout and unknown outcomes stay distinct, but a Nanoda panic while parsing is not told apart from one while checking. A lead is not by itself a kernel bug, and agreement does not prove soundness. Lean 4.36.0's level normalisation misses that `imax 1 (u+1)` equals `u+1` (fixed upstream after 4.36.0), so such mutants are known leads. con-leche treats theorem bodies as opaque, so it rejects a mutant that the official kernel accepts only by unfolding a theorem.
- **Labels.** Arena's expected outcomes apply only to the original exports. A mutant's verdict is unknown until it is observed.

## Development

In `src/`:

- `export.rs` reads an export into typed rows and edits the last value copy-on-write; `term.rs` is the tree form of a replacement and `text.rs` its notation.
- `typing.rs` finds the typed edit sites.
- `arms/` holds the intents and the `random`, `structured` and `model` arms.
- `mutator.rs` turns a request into a mutant and records it; `fuzz.rs` runs calibration and the LibAFL loop; `summary.rs` totals a run.
- `checkers.rs`, `coverage.rs` and `process.rs` run the checkers and read the kernel's profile; `ollama.rs` talks to Ollama; `arena.rs` reads the vendored corpus.

Before committing:

```sh
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Unit tests live in their modules and integration tests in `tests/`. They use stub checkers, LLVM tools and Ollama server, so they need neither Lean, LLVM nor Ollama.

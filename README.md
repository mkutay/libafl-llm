# libafl-llm

`libafl-llm` fuzzes the official [Lean 4](https://lean-lang.org/) kernel with a local language model. It takes a declaration the kernel accepts, picks one small subterm and asks the model to rewrite it. The model can be shown the subterm's local context: its expected type, the binders in scope and the types of the constants it uses. Every new mutant is checked by the official kernel and by two independent checkers, [Nanoda](https://github.com/ammkrn/nanoda_lib) and con-leche, while the official kernel's code coverage is measured.

It is written in Rust on [LibAFL](https://github.com/AFLplusplus/LibAFL). The model is [Gemma 4](https://ollama.com/library/gemma4), served locally by [Ollama](https://ollama.com/). The starting declarations come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena) and are vendored in [`arena/`](arena/README.md).

## Why

The kernel is the small trusted core that has the last word on every Lean proof, so a bug in it could let a false theorem through. Its input is a fully elaborated term, and most changes to such a term are ill-typed. Editing one local subterm keeps the rest of a valid declaration intact, and a language model may write terms that fit where they go.

The research question is whether local context makes the model's mutations more effective per unit of inference cost than less context or mechanical mutation. To answer it, four *arms* answer the same requests on the same seeds, sites and budget, and differ only in how they write the replacement:

| Arm | Replacement written by | Model sees |
| --- | --- | --- |
| `random` | a random term built from the original subterm, bound variables and declared constants, joined by application and identity wrappers | — |
| `structured` | a mechanical edit for the request's intent | — |
| `minimal` | Gemma 4 | the original subterm |
| `typed` | Gemma 4 | the original subterm, its expected type, the binders in scope and the types of its constants |

Each request also carries an *intent*, which says what the edit is for and how it is measured. `structured` makes an edit of that kind, the model arms are told its goal and how it is scored, and `random` ignores it.

| Intent | Edit | Measured by | `structured` edits |
| --- | --- | --- | --- |
| `same` | the same value by a route the kernel must check | new regions from accepted runs | identity application or `let`, eta, delta, structure eta, a numeral as `Nat.succ`/`Nat.zero` or back |
| `near` | a nearly equal value | new checking regions | one variable, constant, sort or literal swapped for another of its kind |
| `boundary` | a value at a typing rule's boundary | new checking regions and verdicts | one universe level rewritten: an equal form, its successor, `imax l 0` or another parameter |
| `cost` | a value that costs more to check | kernel work, checker time and timeouts | 16, 64 or 256 nested identity applications or `let`s |

## How it works

An Arena export is a Lean environment in Lean's export format: one JSON row per line for each name, universe level, expression and declaration, referring to earlier rows by id. Rows share children, so an export is a graph. Only the value of the last declaration is edited.

1. **Calibrate.** Every Arena seed in the chosen group is checked by all three checkers. Seeds that all three accept and that have an edit site form the corpus, and the kernel regions they reach form the baseline. Six invalid Arena exports must be refused and a malformed export must be a parse error everywhere, or the run stops.
2. **Pick a site.** For the next corpus entry, the walker lists its *sites*: subterms of the value whose type is known from an annotation, a visible function domain or inference. A site is a path from the value, the binders in scope and the expected type. The request takes one site uniformly, an intent and a request seed.
3. **Replace.** The arm writes a Lean core term. Prompts print terms in a Lean-like notation (`fun (x : A) => b`, `c.{u} a`, `(p : Prod).1`, `#N` for a variable bound outside the subterm), and the model replies with JSON `{"replacement": "<term>"}` in the same notation.
4. **Edit.** The reply must parse and use only variables, constants and universes in scope. Its rows are appended and the path to the site is copied, so rows shared elsewhere stay unchanged. A reply that fails to parse, is out of scope, equals the original up to binder names or repeats an earlier mutant is recorded but not checked.
5. **Check.** The official kernel (`leanchecker` from a coverage build of Lean), Nanoda and con-leche check identical bytes. The kernel's profile gives the code regions the run reached and how often each ran.
6. **Record.** Each request is one line of `attempts.jsonl`. A disagreement on acceptance, a timeout, a signal, a parse panic or an unexplained outcome is a *lead* and is checked twice more at the end. With `--grow true`, a mutant that all three accept and that reaches a new region joins the corpus.

For example, in the `tutorial/086_PSigma.snd` seed one site is the binder type `PSigma.{u, v} #1 #0`, under `#1 : Sort u` and `#0 : ∀ (a : #1), Sort v`, with expected type `Sort (max (max 1 u) v)`. Asked for `same`, the `typed` arm replied `PSigma.{u, v} #1 (fun (x : #1) => #0 x)`, an eta expansion. All three checkers accepted it, and the kernel ran eta-expansion code in definitional equality that the seed had not reached.

### Measures

- **New regions from accepted runs**, the primary measure: kernel code regions that no seed reached and that a mutant accepted by the official kernel did. It rewards edits that stay valid but take the kernel down another path.
- **New checking regions**: new regions reached by any completed run, accepted or not, excluding code that only builds or catches a kernel exception. It also rewards near misses that the kernel checks deeply before rejecting.
- **Kernel work**: the sum of every kernel region's execution count in a run. Unlike checker time, which is also recorded, it is deterministic.

A region is a span of C++ under `src/kernel/`, not a branch or a path. A new region shows that the kernel ran code the seeds did not, not that it found a bug.

## Setup

Put this repository, a Lean build and the Lean release side by side. You need Rust 1.93.1 or newer and Clang.

1. Build Lean from the [`kernel-coverage`](https://github.com/mkutay/lean4/tree/kernel-coverage) branch of mkutay/lean4: Lean 4.36.0 with a `KERNEL_COVERAGE` option that measures the C++ kernel's coverage. On Linux, also pass `-DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++` to `cmake`.

   ```sh
   git clone --branch kernel-coverage https://github.com/mkutay/lean4
   cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON
   make -C lean4/build/release -j8
   ```

2. Download the official [Lean 4.36.0 release](https://github.com/leanprover/lean4/releases/tag/v4.36.0) for its `bin/con-leche`.
3. Build this crate and the [Nanoda adapter](nanoda/README.md):

   ```sh
   cargo build --release --locked
   (cd nanoda && cargo build --release --locked)
   ```

4. For the model arms, install Ollama, run `ollama pull gemma4:12b-it-q4_K_M` and keep `ollama serve` running.

Coverage is read with the `llvm-profdata` and `llvm-cov` that match the Clang that built Lean. On macOS they are in `$(dirname "$(xcrun --find llvm-cov)")`.

## Run

From this directory:

```sh
cargo run --release --locked -- fuzz --arm typed \
  --lean ../lean4/build/release/stage1/bin/lean \
  --nanoda nanoda/target/release/nanoda-probe \
  --con-leche ../lean-4.36.0-darwin_aarch64/bin/con-leche \
  --llvm "$(dirname "$(xcrun --find llvm-cov)")" \
  --output runs/typed --requests 100
```

`cargo run -- fuzz --help` lists the options and defaults. `--group` selects Arena seeds by name prefix (default `tutorial/`). `--intents` is the list requests draw from uniformly, so repeating an intent weights it (`same,near,near,boundary,cost`).

To compare arms, give them the same `--group`, `--seed`, `--intents` and `--requests`, and `--grow false`. The corpus then stays fixed and every arm gets the same parents, sites, intents and request seeds. Each model request uses its request seed, a JSON schema for the reply, temperature 0.7, top-p 0.9, an 8,192-token context and at most 512 output tokens.

## Output

`--output` must be a new directory. It receives:

- `run.json`: the configuration, model digest and sampling options, and every checker, library and LLVM tool with its hash.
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
- **Verdicts.** Acceptance, typed rejection, parse error, unsupported input, Nanoda checking or parsing panic (a checking panic is how Nanoda refuses an ill-typed term), signal, timeout and unknown outcomes stay distinct. A lead is not by itself a kernel bug, and agreement does not prove soundness. Lean 4.36.0's level normalisation misses that `imax 1 (u+1)` equals `u+1` (fixed upstream after 4.36.0), so such mutants are known leads.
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

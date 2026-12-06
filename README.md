# libafl-llm

Local, context-aware LLM fuzzing of the Lean kernel, written in Rust with [LibAFL](https://github.com/AFLplusplus/LibAFL).

Each request replaces one local subterm of an exported Lean declaration. The replacement comes from a random sampler, a mechanical edit or [Gemma 4](https://ollama.com/library/gemma4) running locally under [Ollama](https://ollama.com/). The model sees either the original subterm or, in addition, its expected type, the binders in scope and the types of the constants it uses. Every new export is checked by the official Lean kernel, [Nanoda](https://github.com/ammkrn/nanoda_lib) and con-leche, and the official kernel's region coverage is measured. The starting exports come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena) and are vendored in [`arena/`](arena/README.md).

The question is whether local context improves mutation per unit of inference cost. The four arms write replacements in one language, Lean core terms as text, and share one request budget:

| Arm | Replacement chosen by | Model sees |
| --- | --- | --- |
| `random` | a uniform random term of the original subterm, bound variables and declared constants, joined by application and identity wrappers | nothing |
| `structured` | a mechanical edit of the request's intent | nothing |
| `minimal` | Gemma 4 | the original subterm |
| `typed` | Gemma 4 | the original subterm, expected type, binders in scope, types of its constants |

Each request also draws an *intent*, which says what its edit is for and how it is measured. `structured` makes an edit of that kind, the model arms are told the intent's goal and how it is scored, and `random` ignores it.

| Intent | Edit | Measure | `structured` edits |
| --- | --- | --- | --- |
| `same` | the same value by a route the kernel must check | new regions from accepted runs | identity application (`beta`) or `let` (`zeta`), eta expansion (`eta`), unfolding the head definition or theorem (`delta`), a structure rebuilt from its projections (`struct_eta`), a numeral with `Nat.succ` or `Nat.zero`, or back (`literal`) |
| `near` | a nearly equal value | checking regions of completed runs | one variable, constant, sort or literal changed to another of its kind (`leaf`) |
| `boundary` | a value at a typing rule's boundary | checking regions and verdicts | one universe level rewritten to an equivalent form, its successor, `imax l 0` or another parameter (`level`), or, without levels, the same in the type of an identity application (`level_annotation`) |
| `cost` | a value that costs more to check | kernel region executions, checker time and timeouts | 16, 64 or 256 nested identity applications (`beta_ladder`) or `let`s (`let_ladder`) |

## How a request works

An Arena export is a Lean environment written as one JSON row per line: names, universe levels and expressions, each with an id, then declarations that refer to them. Rows share children, so the file is a graph. Only the value of the last declaration is edited.

1. **Calibration.** Before the first request, every Arena seed in the selected group that has an edit site is checked by all three checkers. The seeds that all three accept form the corpus, and the kernel regions they reach form the baseline. Six Arena negatives must be refused and a malformed export must be a parse error everywhere, or the run stops.
2. **Request.** The loop takes the next corpus entry in turn. The mutator lists its typed *sites*: subterms of the last declaration's value whose type is known from an annotation, a visible function domain or inference. It picks one site uniformly and draws a request seed and an intent. A site is a path from the value (`lam.body lam.body lam.type`), the number of binders in scope and the expected type.
3. **Replacement.** The arm writes a term for the site. Prompts print the subterm and its context exactly as Lean-like core terms (`fun (x : A) => b`, `c.{u} a`, `(p : Prod).1`, with `#N` for a variable bound outside the subterm). A model replies with JSON `{"replacement": "<term>"}` in the same notation, and the reply parses back to a term. In the `tutorial/086_PSigma.snd` seed, one site is the binder type `PSigma.{u, v} #1 #0`, under two binders `#1 : Sort u` and `#0 : ∀ (a : #1), Sort v`, with expected type `Sort (max (max 1 u) v)`. For intent `same`, a `typed` request showed the model that context and received `{"replacement": "PSigma.{u, v} #1 (fun (x : #1) => #0 x)"}`, an eta expansion of the second argument.
4. **Edit.** The reply is parsed. Its variables, constants and universes must be in scope at the site. Its rows are appended, and the path from the value to the site is copied, so rows that other places share stay unchanged. A reply that does not parse, is out of scope, equals the original up to binder names or repeats an earlier mutant is recorded and not checked.
5. **Check.** The new export's bytes go to the official kernel (`leanchecker --from-export --brief-errors`), Nanoda and con-leche. The official kernel is a coverage build. Its profile becomes the set of kernel code regions the run reached and the sum of their execution counts. The example mutant above was accepted by all three, and its run reached kernel regions for eta expansion during definitional equality that its parent did not.
6. **Record.** The request becomes one line of `attempts.jsonl`. A disagreement on acceptance, or an outcome that no verdict explains, is a *lead* and is checked twice more at the end. With `--grow true`, a mutant that all three accept and that reaches a region no corpus entry reached joins the corpus.

## What the measures mean

- **New regions from accepted runs.** These are kernel code regions that the seeds did not reach and that a mutant accepted by the official kernel did reach. This rewards edits that keep the declaration valid but take the kernel down another path. It is the primary measure for comparing arms.
- **New checking regions.** These are regions beyond the seeds reached by any run that completed, accepted or not, excluding code that only builds or catches a kernel exception. It also rewards near misses that the kernel checks deeply before rejecting.
- **Kernel work.** This is the sum of every kernel code region's execution count in a complete run. It is deterministic, unlike the checker's time, which is also recorded with its timeouts.

A region is a span of C++ source under `src/kernel/` (file, function, lines and columns), not a branch or a path. Regions also count kernel code reached outside type checking: parsing an export builds expressions with kernel functions. A term of a new shape, such as a `let`, also reaches the kernel code that builds and rebuilds such terms, not only the code that checks them. A new region therefore shows that the kernel ran code the seeds did not, not that it found a bug.

## Setup

Install Rust 1.93.1 or newer on Unix, and put this repository, the Lean fork and the Lean release side by side. The official kernel comes from Lean **4.36.0 with kernel coverage**: the `kernel-coverage` branch of [mkutay/lean4](https://github.com/mkutay/lean4) at `01f3bab5ca0e45ab5f2f5b599a70fcf99d698d11`. It adds two things to v4.36.0: the `KERNEL_COVERAGE` build option, which instruments only `src/kernel/` with Clang source-based coverage, and `leanchecker --brief-errors`, which reports a rejection by its kind (such as `(kernel) application type mismatch`) without pretty-printing the terms involved, since printing them calls back into the kernel. `libafl-llm` checks that `lean --version` names this commit. Build it with Clang; on Linux, add `-DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++` to the `cmake` line:

```sh
git clone --branch kernel-coverage https://github.com/mkutay/lean4
git -C lean4 checkout --detach 01f3bab5ca0e45ab5f2f5b599a70fcf99d698d11
cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON
make -C lean4/build/release -j"$(nproc || sysctl -n hw.logicalcpu)"
```

`lean4/build/release/stage1/bin/` then holds `lean` and `leanchecker`. An instrumented program writes `default.profraw` in its working directory unless `LLVM_PROFILE_FILE` is set; `libafl-llm` sets it for every run. con-leche comes from the official [Lean 4.36.0 release](https://github.com/leanprover/lean4/releases/tag/v4.36.0): its `bin/con-leche` is self-contained. On Apple silicon, `lean-4.36.0-darwin_aarch64.tar.zst` has SHA-256 `49acada8749ad1343eff1224a3d2510ac61ed53363d37b5e738e8c587e7deabd` and its `bin/con-leche` `58dec62973c706787b42834f720f00b969f9862948bfc2b7ae6582e5fcb36c63`. The coverage tools are the `llvm-profdata` and `llvm-cov` that match that Clang; on macOS they are in `$(dirname "$(xcrun --find llvm-cov)")`. Build this crate and the pinned Nanoda adapter ([guide](nanoda/README.md)) and, for the model arms, install Ollama:

```sh
cd libafl-llm
cargo build --release --locked
(cd nanoda && cargo build --release --locked)
ollama pull gemma4:12b-it-q4_K_M && ollama serve   # model arms only
```

## Run

From `libafl-llm/`:

```sh
cargo run --release --locked -- fuzz --arm typed \
  --lean ../lean4/build/release/stage1/bin/lean \
  --nanoda nanoda/target/release/nanoda-probe \
  --con-leche ../lean-4.36.0-darwin_aarch64/bin/con-leche \
  --llvm "$(dirname "$(xcrun --find llvm-cov)")" \
  --output runs/typed --requests 100
```

Run `cargo run -- fuzz --help` for the options. `--group` selects the Arena seeds by name prefix (default `tutorial/`), and `--intents` is the list that requests draw from uniformly, so a repeated intent is drawn more often (`same,near,near,boundary,cost`). To compare arms, give them the same `--group`, `--seed`, `--intents` and `--requests` and `--grow false`. The corpus then stays fixed, and every arm visits the same parents, sites, intents and request seeds. Each model request is sent with its request seed, a JSON schema for the reply, temperature 0.7, top-p 0.9, an 8,192-token context and at most 512 output tokens.

## Output

`--output` must be a new directory. It receives:

- `run.json`: configuration, model digest and sampling options, checker binaries, the kernel library and LLVM tools, and their hashes.
- `calibration.json`: verdicts and coverage for every seed and control.
- `attempts.jsonl`: one line per request, with its parent, site, seed, intent, the structured arm's edit family, prompt, model reply, tokens, the replacement as text, disposition (`failed`, `invalid`, `out_of_scope`, `unchanged`, `duplicate` or `checked`), mutant hash, verdicts and coverage (regions reached and kernel region executions). Each site records its path from the value, binder depth and local type. The type is an expression row id in the parent or a serialized core term when computed by inference.
- `regions.json`: the kernel's code regions (file, function, span), which coverage indexes.
- `inputs/` and `prompts/`: every checked export and every prompt, named by SHA-256.
- `leads.json`: the leads with their two repeat checks.
- `summary.json`: the totals. Coverage totals are the kernel's regions, the regions that only build or catch a kernel exception, those the seeds reach, the new regions from accepted runs, the new checking regions, and the number of runs that left partial or no counts. Cost totals are the median and largest kernel work of complete official runs and the official checker's median and longest time and its timeouts. `intents` repeats these totals for the requests of each intent.

## Limits

- The walker starts at the value of the last definition, theorem or opaque constant. It visits application heads and arguments, binder types and bodies, `let` values, projection operands and expressions inside metadata. The empty path selects the whole value. A shared expression has a separate site at each eligible occurrence.
- An annotation, a visible function domain, or inference on the original subterm supplies its local type. Application domains and results account for universe parameters and earlier arguments. Inference is partial. For example, a function type hidden behind a definition can prevent the walker from deriving an argument's type, though the argument may have a type it can infer independently. A walk takes at most 128 sites in pre-order, visits at most 2,048 positions and follows paths of at most 256 edges under at most 64 binders. Individual type computations also have a size and nesting limit.
- A `structured` edit that changes the inside of the subterm, or eta-expands it, copies it whole, so it applies only to a subterm of at most 16,384 nodes nested at most 512 deep; so does `delta` when it changes a definition's universes. `delta` unfolds only definitions and theorems, as the kernel does. `struct_eta` needs a type with one constructor and no indices whose type is written as the structure applied to its parameters; if the type may be a proposition, every field must be a proof, since the kernel projects only proofs out of one. Edits use the visible type and do not reduce it. A request with no edit of its intent at the site is `unchanged`.
- A model may write any core term; a reply that does not parse is `invalid`, and one naming a variable, constant or universe that is not in scope is `out_of_scope`. The prompt does not list the environment's constants, so a model knows only those in the subterm and, for `typed`, in its context. Binder names are dropped, since the kernel ignores them, so replies that differ only in them make the same mutant, and one equal to the original up to binder names is `unchanged`. A `random` term has at most two operators above any leaf and does not regard types; a constant's universes are zero or the declaration's universe parameters. Text is cut off with `…` after a length or 256 nested expressions.
- Coverage is LLVM region coverage of the official kernel's C++ sources and headers under `src/kernel/`: code regions, not branches, and not Nanoda or con-leche. It counts kernel code whichever Lean code calls it: declaration checking, but also the export parser and the replay's own checks. Corpus growth uses accepted exports only.
- A checker that is stopped at its deadline leaves partial counts (continuous mode), which can claim a region it did not reach. Partial counts are recorded but neither admit an export nor count as new regions.
- Verdicts stay distinct: acceptance, typed rejection, parse error, unsupported input, Nanoda checking panic (how Nanoda refuses an ill-typed term), signal and timeout. A lead or a panic is not by itself a kernel bug, and agreement does not prove soundness. The official kernel can also reject a valid term: v4.36.0's level normalisation does not see that `imax 1 (u+1)` equals `u+1`, which upstream Lean fixed after 4.36.0, so such mutants are leads where Nanoda and con-leche accept.
- Arena labels apply to the original exports only. A mutant's verdict is unknown until it is observed.
- Each checker process has a 10-second deadline by default. Output size and descendant processes are not bounded.

## Development

The code, in `src/`:

- `export.rs` reads an export into typed rows (names, levels, expressions, declarations) and edits the last declaration's value copy-on-write. `term.rs` is the tree form of a replacement, and `text.rs` the notation that prints rows and parses replies.
- `typing.rs` finds the typed edit sites by annotation, visible domains and syntax-directed inference.
- `arms/` holds the request intents and the arms: `random.rs`, `structured.rs` and `model.rs`, which builds the prompts and reads the replies.
- `mutator.rs` turns one request into a mutant and records it; `fuzz.rs` runs the LibAFL loop, calibration and totals; `checkers.rs`, `coverage.rs` and `process.rs` run the three checkers and read the official kernel's profile; `ollama.rs` talks to Ollama; `arena.rs` reads the vendored corpus.

```sh
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Unit tests live in their modules and integration tests in `tests/`. The tests use stub checkers, stub LLVM tools and a stub Ollama server, so they need neither Lean, LLVM nor Ollama.

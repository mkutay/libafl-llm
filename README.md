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

The text is exact: the original subterm and its context print as Lean-like core terms (`fun (x : A) => b`, `c.{u} a`, `(p : Prod).1`, with `#N` for a variable bound outside the subterm), and a model's reply in the same notation parses back to a term. A model replies with JSON `{"replacement": "<term>"}`.

## Setup

Install Rust 1.93.1 or newer on Unix. The official kernel comes from Lean **4.36.0 with kernel coverage**: the `kernel-coverage` branch of [mkutay/lean4](https://github.com/mkutay/lean4) at `01f3bab5ca0e45ab5f2f5b599a70fcf99d698d11`, which adds the `KERNEL_COVERAGE` build option and `leanchecker --brief-errors` to v4.36.0. Build it with Clang:

```sh
git clone --branch kernel-coverage https://github.com/mkutay/lean4
cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON
make -C lean4/build/release -j"$(nproc || sysctl -n hw.logicalcpu)"
```

`lean4/build/release/stage1/bin/` then holds `lean` and `leanchecker`. con-leche comes from the official [Lean 4.36.0 release](https://github.com/leanprover/lean4/releases/tag/v4.36.0): its `bin/con-leche` is self-contained. On Apple silicon, `lean-4.36.0-darwin_aarch64.tar.zst` has SHA-256 `49acada8749ad1343eff1224a3d2510ac61ed53363d37b5e738e8c587e7deabd` and its `bin/con-leche` `58dec62973c706787b42834f720f00b969f9862948bfc2b7ae6582e5fcb36c63`. The coverage tools are the `llvm-profdata` and `llvm-cov` that match that Clang; on macOS they are in `$(dirname "$(xcrun --find llvm-cov)")`. Build the pinned Nanoda adapter ([guide](nanoda/README.md)) and, for the model arms, install Ollama:

```sh
cargo build --release --locked
(cd nanoda && cargo build --release --locked)
ollama pull gemma4:12b-it-q4_K_M && ollama serve   # model arms only
```

## Run

```sh
cargo run --release --locked -- fuzz --arm typed \
  --lean lean4/build/release/stage1/bin/lean \
  --nanoda nanoda/target/release/nanoda-probe \
  --con-leche lean-4.36.0-darwin_aarch64/bin/con-leche \
  --llvm "$(dirname "$(xcrun --find llvm-cov)")" \
  --output runs/typed --requests 100
```

Run `cargo run -- --help` for the options. To compare arms, give them the same `--seed`, `--intents` and `--requests` and `--grow false`. The corpus then stays fixed, and every arm visits the same parents, sites, intents and request seeds.

Before fuzzing, the run checks every Arena seed in the selected group that has a site. Seeds accepted by all three checkers form the starting corpus. The run also requires all three checkers to refuse six Arena negatives and report a parse error for a malformed export. An empty starting corpus or a failed control stops the run.

Each request then picks the next corpus entry, one of its edit sites and an intent from `--intents`, asks the arm for a replacement and applies it. A new export is checked by all three checkers, and the official checker's coverage profile is converted into the kernel regions it reached. With `--grow true`, an export joins the corpus when all three checkers accept it and it reaches a kernel region that no corpus entry reached. Acceptance disagreements and unexplained outcomes are *leads*, and each is checked twice more.

## Output

`--output` must be a new directory. It receives:

- `run.json`: configuration, model digest, checker binaries, the kernel library and LLVM tools, and their hashes.
- `calibration.json`: verdicts and coverage for every seed and control.
- `attempts.jsonl`: one line per request, with its parent, site, seed, intent, the structured arm's edit family, prompt, model reply, tokens, the replacement as text, disposition (`failed`, `invalid`, `out_of_scope`, `unchanged`, `duplicate` or `checked`), mutant hash, verdicts and coverage (regions reached and kernel region executions). Each site records its path from the value, binder depth and local type. The type is an expression row id in the parent or a serialized core term when computed by inference.
- `regions.json`: the kernel's code regions (file, function, span), which coverage indexes.
- `inputs/` and `prompts/`: every checked export and every prompt, named by SHA-256.
- `leads.json` and `summary.json`: the leads with their repeat checks, and the totals. Coverage totals are the kernel's regions, the regions that only build or catch a kernel exception (reporting a rejection), those the seeds reach, the new regions beyond the seeds that runs the official kernel accepted reach, the new checking regions that any completed run reaches without the reporting ones, and the number of runs that left partial or no counts. Accepted-run regions reward edits that keep the value by another route; checking regions also reward edits that nearly match or probe a typing rule, which are rejected by design. Cost totals are the median and largest kernel region executions of complete official runs (the sum of every kernel code region's execution count, which is deterministic and resolves small differences in kernel work) and the official checker's median and longest time and its timeouts. `intents` repeats these totals for the requests of each intent.

## Limits

- The walker starts at the value of the last definition, theorem or opaque constant. It visits application heads and arguments, binder types and bodies, `let` values, projection operands and expressions inside metadata. The empty path selects the whole value. A shared expression has a separate site at each eligible occurrence.
- An annotation, a visible function domain, or inference on the original subterm supplies its local type. Application domains and results account for universe parameters and earlier arguments. Inference is partial. For example, a function type hidden behind a definition can prevent the walker from deriving an argument's type, though the argument may have a type it can infer independently. A walk takes at most 128 sites in pre-order, visits at most 2,048 positions and follows paths of at most 256 edges under at most 64 binders. Individual type computations also have a size and nesting limit.
- A `structured` edit that changes the inside of the subterm, or eta-expands it, copies it whole, so it applies only to a subterm of at most 16,384 nodes nested at most 512 deep; so does `delta` when it changes a definition's universes. `delta` unfolds only definitions and theorems, as the kernel does. `struct_eta` needs a type with one constructor and no indices whose type is written as the structure applied to its parameters; if the type may be a proposition, every field must be a proof, since the kernel projects only proofs out of one. Edits use the visible type and do not reduce it. A request with no edit of its intent at the site is `unchanged`.
- A model may write any core term; a reply that does not parse is `invalid`, and one naming a variable, constant or universe that is not in scope is `out_of_scope`. Binder names are dropped, since the kernel ignores them, so replies that differ only in them make the same mutant, and one equal to the original up to binder names is `unchanged`. A `random` term has at most two operators above any leaf and does not regard types; a constant's universes are zero or the declaration's universe parameters. Text is cut off with `…` after a length or 256 nested expressions.
- Coverage is LLVM region coverage of the official kernel's C++ sources and headers under `src/kernel/`: code regions, not branches, and not Nanoda or con-leche. It counts kernel code whichever Lean code calls it: declaration checking, but also the export parser and the replay's own checks. `leanchecker` runs with `--brief-errors`, which reports a rejection by the first line of its error, because pretty-printing the error would also reach kernel code. Corpus growth uses accepted exports only.
- A checker that is stopped at its deadline leaves partial counts (continuous mode), which can claim a region it did not reach. Partial counts are recorded but neither admit an export nor count as new regions.
- Verdicts stay distinct: acceptance, typed rejection, parse error, unsupported input, Nanoda checking panic (how Nanoda refuses an ill-typed term), signal and timeout. A lead or a panic is not by itself a kernel bug, and agreement does not prove soundness.
- Arena labels apply to the original exports only. A mutant's verdict is unknown until it is observed.
- Each checker process has a 10-second deadline by default. Output size and descendant processes are not bounded.

## Development

The code, in `src/`:

- `export.rs` reads an export into typed rows (names, levels, expressions, declarations) and edits the last declaration's value copy-on-write. `term.rs` is the tree form of a replacement, and `text.rs` the notation that prints rows and parses replies.
- `typing.rs` finds the typed edit sites by annotation, visible domains and syntax-directed inference.
- `arms/` holds the arms (`random`, `structured`, `model`) and the request intents.
- `mutator.rs` turns one request into a mutant and records it; `fuzz.rs` runs the LibAFL loop, calibration and totals; `checkers.rs`, `coverage.rs` and `process.rs` run the three checkers and read the official kernel's profile; `ollama.rs` talks to Ollama; `arena.rs` reads the vendored corpus.

```sh
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Unit tests live in their modules and integration tests in `tests/`. The tests use stub checkers, stub LLVM tools and a stub Ollama server, so they need neither Lean, LLVM nor Ollama.

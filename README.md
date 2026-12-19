# libafl-llm

`libafl-llm` fuzzes the official [Lean 4](https://lean-lang.org/) kernel with a local language model ([Gemma 4](https://ollama.com/library/gemma4) for now) using Rust on [LibAFL](https://github.com/AFLplusplus/LibAFL). It takes a declaration the kernel accepts, picks one small subterm and asks the model to rewrite it. The model can be shown the subterm's local context which includes its expected type, the binders in scope, and the types of the constants it uses. Every new mutant is checked by the official kernel and by two independent checkers, [Nanoda](https://github.com/ammkrn/nanoda_lib) and [con-leche](https://github.com/leanprover/con-leche), while the official kernel's code coverage is measured.

The [bundled exports](arena/README.md) come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena). You can also supply your own Lean exports.

## Why

The kernel is the core of Lean, so a bug in it could "verify" a false theorem. Its input is a fully elaborated term and most changes to such a term are ill-typed. Instead, editing one local subterm keeps the rest of a valid declaration intact, and an LLM may write terms that fit where they go.

Does local context make mutations more effective per unit of inference cost? Both arms give the same model the original subterm, the names of the locals in scope and an edit goal. The `minimal` prompt stops there. The `typed` prompt adds the expected type, the type of each binder in scope and the types of up to 12 constants used by the subterm or its type.

Each request carries an _intent_ that sets the goal and the measure of success.

| Intent     | Edit                                            | Measured by                            |
| ---------- | ----------------------------------------------- | -------------------------------------- |
| `same`     | the same value by a route the kernel must check | new regions from accepted runs         |
| `near`     | a nearly equal value                            | new checking regions                   |
| `boundary` | a value at a typing rule's boundary             | new checking regions and verdicts      |
| `cost`     | a value that costs more to check                | kernel work, checker time and timeouts |

## How it works

1. **Calibrate.** Negative controls and a malformed export test the checker setup first. The walker looks for editable sites in the first copy of each distinct export by SHA-256. All configured checkers must accept a candidate and it must have a site that survives the Lean round trip before it joins the initial corpus. The runner prints the selected and admitted seed counts before the first model request.
2. **Pick a site.** For the next corpus entry, the walker lists its _sites_: subterms of the value whose type is known from an annotation, a visible function domain or inference. A site is a path from the value, the binders in scope and the expected type.
3. **Prepare.** Replay the export without its last declaration. Print each site in its local scope and read it back through Lean. Keep sites where writing the term back leaves the original unchanged up to binder names. Both arms sample uniformly from this same list.
4. **Request.** Show a Lean fragment with the goal in a comment. The model replies with one Lean term. Remove a Markdown code span or fence that encloses the whole reply, then elaborate the term in the original scope, including local definitions, without an expected type hint.
5. **Edit.** The reply must parse and use only variables, constants, and universes in scope. Its rows are appended and the path to the site is copied, so rows shared elsewhere stay unchanged. A reply that fails to parse, is out of scope, equals the original up to binder names or repeats an earlier mutant is recorded but not checked.
6. **Check.** The official kernel, Nanoda and con-leche check identical bytes. The kernel's profile gives the code regions the run reached and how often each ran.
7. **Record.** Each request is one line of `attempts.jsonl`. A disagreement on acceptance, a timeout, a signal, a parse panic or an unexplained outcome is a _lead_ and is checked twice more at the end.

### What the model sees

For example, this is the complete `minimal` prompt for the `same` intent at a site in `PSigma.snd`. The first comment lines state the intent's goal, the routes it can take and how a replacement scores. The next three describe the syntax the export's environment supports and the reply.

```lean
-- You are testing the Lean 4 kernel's type checker.
-- Replace the right-hand side of the example with a different term that has the same value, so that the declaration is still accepted.
-- The kernel must show that your term is definitionally equal to the original, for example by beta reduction, unfolding a definition, a `let`, a recursor applied to a constructor, a projection of a structure value, eta expansion or proof irrelevance.
-- Your replacement scores when the kernel accepts it after checking work that the original did not need. A term with a different value is rejected and scores nothing.
-- There is no notation. Write core Lean: `fun (x : A) => b`, `∀ (x : A), B`, `let x : A := v; b`, application `f a`, `@f a` to give implicit arguments, `Prop`, `Type`, `Sort u`, constants with their universes such as `@List.nil.{u}`, literals such as `nat_lit 2` and projections such as `p.1`.
-- Give every binder a type and write `_` for a name you do not use. There are no operators such as `+` or `∧`; for example, `@Eq.refl.{1} Nat (nat_lit 0)` proves `@Eq.{1} Nat (nat_lit 0) (nat_lit 0)`.
-- Use only constants that the environment declares. Reply with only the replacement Lean term, without Markdown, and keep it short.

-- x1 and x2 are in scope.
example :=
  @PSigma.{u, v} x1 x2
```

The `typed` prompt replaces the scope comment with the following Lean declarations and checks. Each dependency has its own universe scope. Showing the expected type separately keeps the example identical in both arms.

```lean
section
  universe u v
  #check (@PSigma.{u, v} : {α : Sort u} → (β : α → Sort v) → Sort (max (max 1 u) v))
end

universe u v
variable (x1 : Sort u) (x2 : x1 → Sort v)

-- Expected type of the replacement
#check (Sort (max (max 1 u) v))
```

One possible reply is `PSigma (fun x : x1 => x2 x)`. Lean infers the implicit arguments. The helper abstracts local variables back to de Bruijn indices. Rust receives the expression and copies the path to this occurrence. The official checker judges the enclosing declaration. A reply can elaborate on its own and still trigger a kernel rejection.

### Measures

- **New regions from accepted runs**, the primary measure: kernel code regions that no seed reached and that a mutant accepted by the official kernel did. It rewards edits that stay valid but take the kernel down another path.
- **New checking regions**: new regions reached by any completed run, accepted or not, excluding code that only builds or catches a kernel exception. It also rewards near misses that the kernel checks deeply before rejecting.
- **Kernel work**: the sum of every kernel region's execution count in a run. Unlike checker time, which is also recorded, it is deterministic.

A region is a span of C++ under `src/kernel/` in the Lean code.

## Setup

Use Rust 1.93.1 or newer and Clang. From the directory containing `libafl-llm/`, build the pinned Lean 4.36.0 kernel with coverage and install Nanoda 0.4.33. [Lean build requirements](https://github.com/mkutay/lean4/blob/ecf6e526fbab154bce752432c3d71a80f757bacf/doc/make/index.md)

```sh
git clone --branch kernel-coverage https://github.com/mkutay/lean4 &&
  git -C lean4 checkout --detach ecf6e526fbab154bce752432c3d71a80f757bacf &&
  cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON \
    -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ &&
  cmake --build lean4/build/release --parallel 8

cargo install --locked --git https://github.com/ammkrn/nanoda_lib \
  --rev 7aa17cf6d5aca6a298db935f5a317076db2d1e25 \
  --root nanoda --bin nanoda_bin nanoda_lib
```

Use `bin/con-leche` (revision `b46cb0e`) from the Lean 4.36.0 release, or reuse that revision from `lean4/build/release/stage1/bin/con-leche`. The runner passes `--verified --jobs=1`. [Lean 4.36.0 release](https://github.com/leanprover/lean4/releases/tag/v4.36.0)

If you use Elan, install the release with `elan toolchain install v4.36.0` and find the binary with `ELAN_TOOLCHAIN=v4.36.0 elan which con-leche`.

Install Ollama, start `ollama serve` and run `ollama pull gemma4:12b-it-q4_K_M`.

## Run

Run from `libafl-llm/` with your con-leche path and the LLVM tools that match the Clang used to build Lean. On Linux, replace the first line with `llvm_bin=$(llvm-config --bindir)` using the matching `llvm-config`.

```sh
llvm_bin=$(dirname "$(xcrun --find llvm-cov)")
cargo run --release --locked -- fuzz --arm typed \
  --lean ../lean4/build/release/stage1/bin/lean \
  --nanoda ../nanoda/bin/nanoda_bin \
  --con-leche ../lean-4.36.0-darwin_aarch64/bin/con-leche \
  --llvm "$llvm_bin" \
  --output runs/typed
```

`cargo run -- fuzz --help` lists the options and defaults. The example selects the 90 tutorial candidates in [seeds.json](arena/corpus/inputs/seeds.json). Use `--group tutorial/0` to select a name prefix or `--group ''` for all 122 candidates.

Pass `--seeds path/to/exports` to use the regular `.ndjson` files directly in a directory. For a pinned selection, pass a JSON manifest with a `revision` string and a `files` object mapping relative `.ndjson` paths to their lowercase SHA-256 hashes. With either explicit source, all names are selected unless you pass `--group`. Names omit the extension and are sorted lexicographically.

The six [negative controls](arena/corpus/inputs/controls.json) stay fixed when you change seeds. To use your own rejection fixtures, pass a separate directory or manifest with `--controls`. Each selection must be nonempty.

`--intents` is the list requests draw from uniformly, so repeating an intent weights it (`same,near,near,boundary,cost`). To compare `--arm minimal` and `--arm typed`, keep the same input files, `--group`, `--seed`, `--intents` and `--requests`, and set `--grow false`. Both arms then get the same parents, sites, intents and request seeds.

The CLI requires both comparison checkers. In the Rust API, `fuzz::Config::comparisons` maps each `checkers::Comparison` to its executable path. Include `Nanoda`, `ConLeche`, both, or neither. Official Lean always runs and supplies coverage.

Each model request uses its request seed and asks for plain Lean text. The defaults are `--temperature 0.7`, `--top-p 0.9`, `--num-ctx 8192` context tokens and `--num-predict 512` output tokens. Set `--model-timeout-ms` for Ollama requests (default 300,000 ms) and `--timeout-ms` for checker processes (default 10,000 ms).

## Output

`--output` must be a new directory. It receives:

- `run.json` records the output `schema_version` (3), Lean frontend binary and helper source hashes, seed and control paths and revisions, settings, model digest, checker options, reported versions and source pins (`expected_revision`), and SHA-256 hashes of the checkers, kernel library and LLVM tools.
- `calibration.json` records the names and SHA-256 hashes of seeds and controls in order. Checked inputs have verdicts and coverage. For skipped seeds, `skipped.reason` is `duplicate`, `parse_error`, `unsupported_declaration`, `traversal_error`, `no_sites` or `no_faithful_sites`. The `sites` count is before the round trip and `eligible_sites` is the surviving count for accepted candidates. Parsing and traversal errors include a diagnostic in `skipped.detail`.
- `attempts.jsonl`: one line per request: parent, site, intent, prompt hash, raw Lean reply, tokens, disposition (`failed`, `invalid`, `out_of_scope`, `unchanged`, `duplicate` or `checked`), verdicts and coverage.
- `regions.json`: the kernel's code regions (file, function, span), which coverage indexes.
- `inputs/` and `prompts/`: every checked export and every prompt, named by SHA-256.
- `leads.json` records leads and the repeat checks completed for each.
- `summary.json` totals dispositions, verdicts, new regions, partial profiles, official timeouts, tokens and time for the whole run and for each observed intent. It records the region catalog and baseline counts, lead counts and final corpus size once for the run.

Each attempt records `tokens` as `[prompt_tokens, output_tokens]` or `null` when either count is missing. The summary totals complete pairs and counts model requests without a pair in `requests_missing_tokens`.

An explicit checker setup error stops the run and names the checker. Its result and any earlier results for the input are kept in `calibration.json`, `attempts.jsonl` or `leads.json`, depending on when it occurred. If a checker or coverage error stops the campaign, the attempt log keeps the request, its token counts when available and the error. The region catalog is written alongside the calibration log. A failed final digest lookup reports an error after writing `summary.json` with `model_unchanged: null`.

Each `checked` record pairs the verdict and elapsed seconds under `official` and under each name in `comparisons`. The summary counts combinations such as `official=Rejected/nanoda=Panic/con-leche=Rejected`. A lead reproduces when each named verdict matches on both repeats. Timing can vary.

Run `python3 scripts/analyze.py runs/typed` to count kernel errors and report the upper median and maximum of official checker time and kernel work, overall and by intent. Only complete profiles with recorded execution counts contribute to kernel work. Missing measurements appear as `null`. Runs that predate intents have an empty `intents` object.

## Limits

- **Sites.** Only the value of the last definition, theorem or opaque constant is edited. Types come from annotations, visible function domains and partial inference that never unfolds definitions, so some subterms have no site. A walk takes at most 128 sites. Exclude unprintable terms and fields over the UTF-8 limits of 1,200 bytes for the term, 600 for its type and 400 per binder or dependency type. A simplification that changes the original expression excludes the site even if the expressions are definitionally equal.
- **Lean frontend.** The runner compiles the embedded [helper](src/Bridge.lean) once per run with the pinned `--lean` executable. It uses Lean's term parser and allows a subset including applications, lambdas, dependent functions, lets, projections, sorts and literals. Commands, tactics, synthetic holes and unsupported syntax are invalid replies. A hole `_` may name an unused binder or stand for a term that unification determines; an unsolved hole makes the reply invalid. Exported declarations omit notation and instance registrations, so some ordinary Lean source will fail to elaborate. The helper disables the binder annotation registration check and automatic implicit binding. It never adds the declaration under test to the environment. Its processes have a 60-second deadline. Their profiles do not contribute to coverage.
- **Model.** The prompt does not list the environment's constants, so the model knows only those in the subterm and, for `typed`, its context. Binder names are dropped, as the kernel ignores them.
- **Coverage.** Only the official kernel is measured, not Nanoda or con-leche. Regions include kernel code called by the export parser, not only by checking. A rejected run's coverage ends at the rejected declaration, so error printing is excluded. A run stopped at its deadline leaves no complete profile, so it neither adds regions nor admits an export.
- **Processes.** Each checker process has a deadline (10 s by default, `--timeout-ms`). Output size and descendant processes are not bounded.
- **Verdicts.** Acceptance, typed rejection, parse error, setup error, unsupported input, Nanoda panic, signal, timeout and unknown outcomes stay distinct. A setup error supplies no acceptance verdict. Nanoda can panic while parsing or checking. A lead alone does not establish a kernel bug, and agreement does not prove soundness. Lean 4.36.0's level normalisation misses that `imax 1 (u+1)` equals `u+1` (fixed upstream after 4.36.0), so such mutants are known leads. con-leche treats theorem bodies as opaque, so it rejects a mutant that the official kernel accepts only by unfolding a theorem.
- **Labels.** Arena's expected outcomes apply only to the original exports. A mutant's verdict is unknown until it is observed.

## Development

In `src/`:

- `export.rs` reads an export into typed rows and edits the last value copy-on-write; `term.rs` is the tree form of a replacement and `lean.rs` exchanges expressions with `Bridge.lean`.
- `typing.rs` finds the typed edit sites.
- `arms.rs` defines the two context settings and four intents. `model.rs` caches eligible sites and builds prompts.
- `mutator.rs` turns a request into a mutant and records it; `fuzz.rs` runs calibration and the LibAFL loop; `summary.rs` totals a run.
- `seed.rs` loads seed candidates and negative controls. `checkers.rs`, `coverage.rs` and `process.rs` run the checkers and read the kernel's profile. `ollama.rs` talks to Ollama.

The Python scripts in [scripts/](scripts/) use the Python 3.9+ standard library. [download_arena.py](scripts/download_arena.py) refreshes the [Arena exports](arena/README.md#refresh) and [analyze.py](scripts/analyze.py) reports diagnostics from recorded runs.

Before committing:

```sh
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s scripts
```

Rust unit tests live in their modules and integration tests in `tests/`. Tests run offline using Python 3 and shell fixtures for the Lean frontend, checkers and LLVM tools. Campaign tests pass fixed replies to `fuzz::run_with_model` and the Ollama client uses JSON fixtures in its unit tests.

For Python lint, formatting and type checks, run `uv run --locked ruff check .`, `uv run --locked ruff format --check .` and `uv run --locked ty check` from `scripts/`.

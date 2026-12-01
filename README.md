# Context-aware local Lean mutation with LibAFL

This Rust project investigates local mutation of Lean programs and the context an LLM needs to exercise a selected Lean component. It provides a Lean execution backend, a bounded LibAFL mutation loop, fixed-site elaborator studies with local Gemma 4 models, and a differential kernel feasibility pilot.

## Build and test

Requires Rust 1.93.1 or newer and Unix. Tested on macOS arm64 with Rust 1.98.1. LibAFL 0.16.1 is pinned to upstream revision `8cff4abf9e17ecde46365043b1c6ff2395771fbf`; Cargo fetches it directly. A sibling framework checkout is unnecessary.

From this repository:

```sh
cargo build --locked
cargo test --locked
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
```

The first build needs network access for dependencies; subsequent builds can use `--offline` when cached. Tests use small process fixtures and run without Lean or Python.

## Download Arena inputs for mutation

Use Kernel Arena's existing exported tests as the initial corpus. LLM work can then focus on mutation of those inputs. The [Arena importer guide](experiments/arena/README.md) documents provenance, seed selection and the separation between upstream expectations and local checking.

```sh
cargo run --locked -- arena fetch --output-dir runs/arena
cargo run --locked -- arena seeds \
  --input-dir runs/arena --group tutorial --output runs/arena/tutorial-seeds.json
cargo run --locked -- arena verify --input-dir runs/arena
```

`fetch` requires `curl` and downloads the published test bundle, results metadata and Arena source at the exact metadata revision. Add `--revision FULL_GIT_SHA` to require a particular snapshot. Import/selection/verification are implemented in Rust; downloaded scripts are never executed. The original corpus is preserved, with unsupported or unavailable inputs accounted for.

On 1 December 2026, revision `e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b` provided **242 verified exports**, including 140 accepted, 98 rejected and four unspecified cases recovered from the source snapshot. All 278 metadata rows are retained; ten large and 26 undistributed cases are recorded as unavailable. The conservative list has **122 axiom-free seed candidates**, including **90 tutorial candidates**. They require local checker calibration before mutation; this import runs no models or checkers. A seed's expected result is not inherited by its mutants.

The [calibration and mutation workflow](experiments/arena/README.md#calibrate-the-selected-parents) now connects these selections to official Lean, Nanoda and con-leche. `arena check` calibrates originals and controls; `arena mutation-plan` freezes typed local sites and structured edits; `arena mutate` runs that exact proposal. `arena analyze` verifies saved observations and scoped transformations offline. The existing `kernel-coverage` commands also support these archives, comparing actual mutant coverage with the common parents/control union. This is a bounded structured baseline with no model calls or adaptive corpus admission.

## Calibrate a differential kernel experiment

The [kernel pilot guide](experiments/kernel-pilot/README.md) describes shared exported declarations for official Lean 4.36.0, pinned Nanoda and the release's con-leche checker. It includes positive metamorphic controls, deliberate invalid core terms and a parser control. The Rust runner saves every outcome through a LibAFL command executor; this is a fixed calibration catalog with no model calls or coverage-guided corpus admission.

Build the small [Nanoda adapter](experiments/kernel-pilot/nanoda-adapter/Cargo.toml) first, following the guide. Then run:

```sh
cargo run --locked -- kernel-pilot \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/kernel-pilot/nanoda-adapter/target-coverage/release/nanoda-probe \
  --output-dir runs/kernel-calibrated --profiles true
cargo run --locked -- kernel-coverage \
  --input-dir runs/kernel-calibrated \
  --llvm-bin /absolute/path/to/matching/rust/llvm-tools/bin \
  --output-dir runs/kernel-coverage
```

The default depth 8 and two repeats produce 68 case opportunities, 61 distinct exports and 408 checker processes, plus two setup executions and two version queries. The coverage command measures LLVM code regions in three Nanoda checking files, verifies repeated sets/counts and checks that the parser control reaches none of them. It excludes parsing, adapter code and other helper files. Its separate report is required for any coverage claim; the verdict-only report records `native_coverage_measured: false`.

Rebuild both reports without launching targets, LLVM tools or requiring the original binaries:

```sh
cargo run --locked -- kernel-analyze --input-dir runs/kernel-calibrated
cargo run --locked -- kernel-coverage-analyze \
  --input-dir runs/kernel-calibrated --coverage-dir runs/kernel-coverage
```

Checking-stage Nanoda panics remain separate from typed rejection: Nanoda uses assertions for invalid judgments. A panic alone is not a defect report. Parser failures, unsupported inputs, signals, timeouts and missing records cannot satisfy the negative kernel controls. The guide explains the supported domain, archive verification and measurement limits.

## Run the current experiment

Use Lean **4.36.0**, revision `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`, from the [official release](https://github.com/leanprover/lean4/releases/tag/v4.36.0). Supply the executable path; the runner verifies the revision.

```sh
cargo run --locked -- experiment \
  --lean /absolute/path/to/lean \
  --output-dir runs/cache-pilot
```

The output directory must be new. This one Rust command runs:

1. Three bounded catalog trials: RNG seed 1, an exact seed-1 repeat, and RNG seed 2.
2. Five inference controls with explicit outcome and trace-count predictions.
3. Verification of sources, local-edit boundaries, hashes, parent provenance, calibration, recorded traces, corpus admission and consistency replays.
4. Offline comparisons of four admission policies and exhaustive ordering analysis for the small catalog.

Orchestration calls the Rust execution and campaign functions directly. Only Lean runs as a target subprocess. The fixture inputs are [one plan, one expectations file and five Lean sources](experiments/instance-cache/README.md); defaults are embedded in the binary, so its working directory does not matter.

With the shipped fixtures, the suite performs **41 candidate evaluations**: three trials with eight main, two calibration and two consistency evaluations each, plus five inference controls. Version/setup queries are excluded. Repeated evaluations are engineering checks; they are not 41 unique programs.

The output contains:

| Path                                            | Contents                                                                              |
| ----------------------------------------------- | ------------------------------------------------------------------------------------- |
| `plan.json`, `controls.json`, `controls/*.lean` | Exact input snapshots                                                                 |
| `provenance.json`                               | Executable/lockfile/fixture hashes, platform, Lean version and deadline               |
| `seed-*/`                                       | Complete campaign reports, journals, sources, calibration and checker replays         |
| `controls/*.json`                               | Raw control execution records                                                         |
| `report.json`                                   | Verified comparisons, budgets, predictions, stability checks and unique-source counts |
| `feedback-comparison.csv`                       | Four offline policies per trial, suitable for a spreadsheet                           |

Generated runs under `runs/` are ignored by Git and excluded from Cargo's source package. Rebuild the derived report from its saved inputs without Lean:

```sh
cargo run --locked -- analyze --input-dir runs/cache-pilot
```

Analysis verifies the raw artifacts before replacing the derived JSON/CSV. It does not re-execute Lean or change campaign reports. CLI status 2 indicates a runner/configuration error or failed experiment checks; completed expected diagnostic rejections are valid experiment observations. Inspect the saved report for failed predictions or consistency checks.

## Change the fixtures or run one catalog

Edit the shipped files and rebuild, or pass a fixture directory containing `plan.json`, `controls.json` and `controls/<id>.lean`:

```sh
cargo run --locked -- experiment \
  --lean /absolute/path/to/lean \
  --fixtures experiments/instance-cache \
  --output-dir runs/modified-pilot
```

`--fixtures` reads the files at runtime. Keep predictions explicit when changing controls. For a single custom catalog:

```sh
cargo run --locked -- campaign \
  --lean /absolute/path/to/lean \
  --plan experiments/instance-cache/plan.json \
  --output-dir runs/one-catalog \
  --steps 8 --rng-seed 1 --timeout-ms 10000
```

The loop uses `StdState`, `StdFuzzer`, `QueueScheduler`, `StdMutationalStage` and `MaxMapFeedback`. It replaces one declaration body while preserving the prefix/suffix. Catalogs contain 2–256 unique choices, sampled without replacement, with sources capped at 16384 bytes. The seed executes separately; an exhausted mutation step skips execution. The full experiment schedules one step per choice, exhausting the pool with one skip.

Calibration requires a repeatable cache-hit signal. Feedback uses 16 boolean count-bucket features for cache-only `new`/`cached` events and ignores goal text and acceptance. All inputs are saved, including rejections and candidates omitted from the corpus. Checker-mode replays run separately on every input with cache hits and contribute no feedback. The report records the replay's cache hits, outcome agreement, diagnostic agreement for rejections, alarm and evidence completeness. A rejection can pass when its replay reaches a hit and reproduces the ordinary diagnostic after adjusting for the inserted checker line.

Journals are atomically replaced before admission and immediately after a decision becomes known. An interrupted record can contain a pending `null`; final verification requires completed decisions. Trace formats outside the pinned parser stop the campaign after recording the candidate.

## Observe elaborator behavior

```sh
cargo run --locked -- observe-elaborator \
  --lean /absolute/path/to/lean \
  --output /tmp/lean-elaborator-observations.json
```

This uses the pinned Lean executable and the embedded eight-body catalog through the same LibAFL command executor as the campaign. It runs each body twice with cache-only tracing and twice with detailed instance-search tracing. The report includes raw JSON diagnostics, process records and separate event counts for the replacement line and the rest of the file. Use a fresh output filename. Exit status 2 indicates an execution error or a failed repeatability or exit-status check, with completed abnormal target executions preserved in the report.

Detailed instance-search tracing changes the cache key. These runs observe two separate configurations. The source positions belong to outer trace messages, and nested events share that position. The counts describe trace events in the controlled fixture. The campaign continues to use its cache-only feedback.

## Run the fixed-site structured baseline

```sh
cargo run --locked -- fixed-sites \
  --lean /absolute/path/to/lean \
  --output-dir runs/fixed-sites
```

This prepares a comparison with source-conditioned model edits. The [pilot fixture](experiments/fixed-sites/pilot.json) supplies three manually chosen declaration bodies, their controls and the exact prompt instruction. One site tests whether the result varies with the instance value, one exercises alias reducibility and one uses a cache entry primed in a different local binder context. The binder site adapts Lean's [pinned regression](https://github.com/leanprover/lean4/blob/611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9/tests/elab/tc_cache_fvar_norm.lean).

Use a fresh output directory. The command checks nine control bodies twice against their predicted exit, target-class events and output pair where applicable. It then applies five deterministic transformations to two terms at each site, for 30 structured attempts. Every attempt starts from the same site seed. The 18 calibration evaluations are accounted for separately. Model sampling is the following stage.

Each site directory contains the exact model-visible `prompt.txt` and one JSON record per executed body with the complete source, process outcome, raw diagnostics and observations. `provenance.json` pins the local run and `report.json` collects the results. Only cache events attached to a line of the replacement and naming the selected class enter the body observations. A known query after the declaration checks that tracing is active. Missing or unparseable evidence is recorded as an observation error. The command exits with status 2 if calibration fails or a structured observation is incomplete.

## Run Gemma 4 through Ollama

The pilot uses the regular `ollama` CLI and its default model store. It was tested on macOS arm64 with Ollama 0.40.16. If the CLI reports that it cannot connect to the local server, start `ollama serve` in another terminal. To download the 12B model for the prompt-format comparison and use it interactively, run

```sh
ollama pull gemma4:12b-it-q4_K_M
ollama run gemma4:12b-it-q4_K_M
```

First run the fixed-site baseline above. Each wording gets ten replies per site. The `plain-lean` wording replaces “Return only one replacement term.” with “Return the replacement as plain Lean source with no Markdown backticks.” The `no-backticks` wording keeps the original sentence and appends “Do not use Markdown backticks.” Each run archives its prompts and sampling parameters. You can reuse an archived original run for a paired comparison when its model, prompts and per-seed settings match.

```sh
cargo run --locked -- sample-gemma --model 12b --prompt-format original \
  --baseline runs/fixed-sites --output-dir runs/gemma-samples
cargo run --locked -- sample-gemma --model 12b --prompt-format plain-lean \
  --baseline runs/fixed-sites --output-dir runs/gemma-plain-samples
cargo run --locked -- sample-gemma --model 12b --prompt-format no-backticks \
  --baseline runs/fixed-sites --output-dir runs/gemma-no-backticks-samples
```

The collector invokes `ollama create` to apply temperature 0.7, top-p 0.9, context 4096, prediction limit 128 and seeds 1–10 to the downloaded model. For each seed it pipes each selected prompt into its own `ollama run --think=false --verbose --nowordwrap` process and removes its temporary settings tag. The archive contains the prompts, unmodified replies, CLI stderr with token counts and timings, per-seed settings and model provenance. The defaults are 12B, the original wording and all three sites. To reproduce the earlier E4B pilot, use `ollama pull gemma4:e4b-it-q4_K_M` and pass `--model e4b --prompt-format original`.

Copy `runs/gemma-samples/review-template.json` to `runs/gemma-samples/review.json`. Inspect each reply. Set its `skip_reason` to `null` for an ordinary local term, including an attempted term with type or syntax errors. Otherwise record a reason such as `whole_declaration` or `inline_markdown`. The protocol accepts bare terms and one enclosing Lean code fence and preserves relative indentation. The review uses stdout hashes so each decision identifies the exact reply.

```sh
cargo run --locked -- check-gemma --lean /absolute/path/to/lean \
  --samples runs/gemma-samples --review runs/gemma-samples/review.json \
  --output-dir runs/gemma-checked
```

Review and check each run in its own output directory. Apply the same scoring rule, including the allowance for one enclosing Lean code fence. Each checked report accounts for every request. Pair rows by site and seed. Each evaluated body has its effective source, raw Lean diagnostics and the same body-local observations as the structured baseline.

The checker verifies each prompt against the fixture and the recorded condition. New archives also bind each reply and review to the prompt's SHA-256 digest. The report separates skipped replies from evaluated replies with missing observations. The checker exits 2 after writing the report if any evaluated row has an incomplete observation.

Verify a checked archive and rebuild its per-site counts and site/seed rows without Lean or Ollama.

```sh
cargo run --locked -- summarize-gemma \
  --samples runs/gemma-samples --checked runs/gemma-checked
```

The summary recomputes observations from the saved Lean diagnostics and verifies effective sources against reviewed bodies. For earlier archives it verifies the archived prompts against the fixture and condition. Only new collections carry the per-reply prompt digests.

### Compare context at the alias site

Each of these commands samples the alias site at seeds 1–10. The named-constructor prompt spells the visible instance body as `CacheProbe.mk`. The hidden-instance prompt omits that declaration. Both conditions use the `no-backticks` instruction. Use the alias rows from a full `no-backticks` run with the same model and per-seed settings as the paired reference.

```sh
cargo run --locked -- sample-gemma --model 12b --prompt-format no-backticks \
  --alias-context named-constructor --baseline runs/fixed-sites --output-dir runs/gemma-alias-named
cargo run --locked -- sample-gemma --model 12b --prompt-format no-backticks \
  --alias-context hidden-instance --baseline runs/fixed-sites --output-dir runs/gemma-alias-hidden
```

Use the same review and `check-gemma` procedure above. The checker takes the selected site from the sample provenance, inserts each eligible reply in the original full Lean file and reports body-local searches for the selected class.

### Compare context for instance selection

The [instance-selection fixture](experiments/fixed-sites/instance-selection.json) marks the dictionary expression at a field-bearing site. Its controls distinguish looking up the default instance, looking up a higher-priority scoped instance, using a local instance and returning a dictionary directly. The baseline repeats eight controls and then checks ten structured edits. Lean's detailed JSON trace records the answer to each exact target query on the replacement, and the retained evaluation records the two tags.

```sh
cargo run --locked -- fixed-sites --study instance-selection \
  --lean /absolute/path/to/lean --output-dir runs/selection-baseline
cargo run --locked -- sample-gemma --model 12b --prompt-format no-backticks \
  --instance-context full --baseline runs/selection-baseline --output-dir runs/selection-full
cargo run --locked -- sample-gemma --model 12b --prompt-format no-backticks \
  --instance-context hidden --baseline runs/selection-baseline --output-dir runs/selection-hidden
```

The hidden prompt omits the fixture's scoped instance declaration. Review each run and use `check-gemma` to insert the replies in the same complete fixture. Compare the target search result, acceptance and tag pair from each check. The same output tag can arise through synthesis or a direct reference to the instance.

In the recorded pilot, Lean accepted 19 of 20 model edits. All 19 used constructors directly. The structured scope edit selected the registered alternate and yielded its tag, and the structured local-instance edit selected the local dictionary.

### Compare a free body with a protected lookup

The `returned-instance` study presents the full scoped-instance fixture to both arms. The free arm can replace the marked term. The protected arm permits `open scoped … in` and anonymous `letI` wrappers around the fixture's final `inferInstance`. The embedded [Lean parser](experiments/fixed-sites/returned-instance.lean) checks complete terms and locates the returned token. The checker reinserts that original token and matches the exact start and end of the outer trace. Free-arm attribution follows the supported syntax that returns its continuation. Ambiguous and unsupported cases with observed searches are recorded as unknown.

```sh
cargo run --locked -- fixed-sites --study returned-instance \
  --lean /absolute/path/to/lean --output-dir runs/returned-baseline
cargo run --locked -- sample-gemma --model 12b --prompt-format no-backticks \
  --baseline runs/returned-baseline --output-dir runs/returned-samples
```

Calibration checks eight bodies twice at each of two alternate tags. Sampling from this baseline issues both requests for each seed from 11 through 20, shuffling a balanced order with seed 20261120. Both arms in a pair use the same settings tag. Review the replies as above, then pass the returned-instance sample and review paths to `check-gemma` and `summarize-gemma`.

Each eligible reply is checked with the original alternate tag and a held-out tag. Success requires an accepted change, an attributed lookup selecting the registered alternate in both runs, and outputs that follow the tag change. Local selection, a query elsewhere in the body and a direct dictionary return remain visible as separate observations. Skips count toward the request budget. The report counts parser executions separately from candidate evaluations and saves both complete sources for each evaluated reply.

## Compare prompts at coercion arguments

Each of the 12 standalone Lean files marks one argument of a retained function call. Two files serve prompt development and ten serve held-out evaluation. Six files were written by two Sol models. The others use instances from Lean's library or adapt examples from its test suite and reference manual. The manifest gives each file's origin, expected types, two-input output and control expressions. [Corpus and sources](experiments/coercions/manifest.json) · [Lean fixtures](experiments/coercions/fixtures/)

```sh
lean_bin=/absolute/path/to/lean
study=runs/coercions-held-out
cargo run --locked -- coercions prepare --lean "$lean_bin" --split held-out --seeds 6 --worked-form typed --run "$study"
cargo run --locked -- coercions sample --model 12b --run "$study"
cargo run --locked -- coercions check --lean "$lean_bin" --run "$study" --output-dir "$study/checked"
cargo run --locked -- coercions summarize --run "$study" --checked "$study/checked"
```

Run from the crate root. Preparation needs the pinned Lean executable and a fresh run directory. Sampling needs the local Ollama service and the installed model. Checking needs a fresh output directory. Summarization verifies the archive offline. To reproduce development, use a separate run directory with `--split development --seeds 3 --worked-form example`. A custom corpus can be supplied with `--fixtures DIR` using the same manifest and marker layout.

Preparation runs each seed, known changed argument, source-ascribed alternative and coercion bypass twice. One development file adds a discarded inner coercion. A successful seed trace supplies the expression's type and the call's parameter type. The runner saves the prompts and order before sampling. Each file and seed receives three requests against the original marked source. The baseline describes the mutation goal, the second prompt adds the type pair, and the third also gives an unrelated worked example. The `typed` version explicitly requests an outer source-type annotation. Over six seeds each file receives every possible ordering of the three prompts once. The hidden `#eval` inputs, control expressions and trace flags stay out of the prompts. [Prompt construction and scheduling](src/fixed_sites/coercions.rs)

The checker accepts a bare term or one enclosing Lean fence, parses the whole replacement with Lean, and preserves every request in its denominator. A confirmed edit changes the seed text, compiles, changes the pair produced by the two hidden evaluations, and records one successful source-to-parameter `CoeT` root at the exact parenthesized argument. Checking the same body again with its source type explicitly ascribed must reproduce both the conversion at the call and the new pair. The report separates syntax skips, elaboration rejections, local and whole-argument searches, missing observations, duplicate terms, paired outcomes and costs. Terms are distinguished by their text within each file. [Term parser](experiments/coercions/argument-parser.lean) · [Range and result attribution](src/fixed_sites/coercions/observation.rs) · [Checking and offline reports](src/fixed_sites/coercions/check.rs)

The original study uses the default `--syntax standalone`. A separate replay with `--syntax retained-ascription` also admits a type annotation such as `newValue : SourceType` when the caller's existing parentheses enclose one complete Lean type-ascription node. Both modes insert the same extracted reply into the retained caller. Run the second check with the same sample directory and a fresh output directory to measure the effect of this admission rule.

The 22 November 2026 run collected 18 development and 180 held-out Gemma 4 12B replies. On the ten held-out files the original rule confirmed 23/60 baseline, 11/60 type-hint and 20/60 worked replies. Allowing the retained type ascription in a post hoc replay raised the worked count to 32/60. The 12 extra confirmations were all on the finite-number and signed-offset fixtures. Both checks had complete observations for every eligible argument. [Finite-number fixture](experiments/coercions/fixtures/core_fin.lean) · [Offset fixture](experiments/coercions/fixtures/sol61_offset.lean)

`plan.json` contains the fixtures, exact prompts, sampling order and build provenance. Repeated controls are under `controls/`. Raw model output, seed settings and model provenance are under `samples/`. The checking directory contains the parser execution, one record per request with complete Lean sources and diagnostics, and `report.json`. The offline command verifies the bound artifacts and recomputes the observations and totals.

## Execute one source file

```sh
cargo run --locked -- execute \
  --lean /absolute/path/to/lean \
  --source experiments/instance-cache/controls/direct.lean \
  --output /tmp/lean-execution.json
```

The original flag-only single-run syntax is also supported. The source runs as `Probe.lean` in a fresh temporary directory. Imports resolve through Lean's installation or `LEAN_PATH`; Lake project setup is not implemented. Reports contain the raw output, timing, source hash, process outcome and observational flags. Single executions default to a 20-second deadline; experiments/campaigns default to 10 seconds per candidate.

| Process fact      | `outcome`              | LibAFL classification |
| ----------------- | ---------------------- | --------------------- |
| Exit 0            | `exit_zero`            | `Ok`                  |
| Exit 1            | `diagnostic_rejection` | `Ok`                  |
| Other normal exit | `abnormal_exit`        | `Ok`                  |
| Signal            | `signal`               | `Crash` candidate     |
| Deadline          | `timeout`              | `Timeout`             |

`execute` returns CLI status 0 when it writes a completed record, including rejections/timeouts. Its panic, `sorryAx` and controlled `CHECK_RESULT_*` marker flags scan raw output and require interpretation. They are not coverage or general validity oracles. Output capture uses temporary files to avoid full-pipe stalls. The deadline kills the direct child; descendant cleanup and output-size limits remain unimplemented.

## Interpretation and next work

The current catalog demonstrates repeatable local edits and observations. Cache counts collapse distinct searches; their feature union can discard different count combinations and admit rejected parents. Offline replay compares admission of fixed observations, not alternative fuzzing effectiveness. Exhaustive analysis fixes the initial source and enumerates replacement orders only when there are at most nine candidates; larger catalogs report `null` for that analysis.

Accepted edits can erase useful test behavior, while rejected edits can reach it. Source or final-term differences do not establish additional implementation coverage. Seed assertions and process failures require attribution before claiming a Lean defect. Trace output is trustworthy only within the controlled fixture assumptions; unrestricted metaprograms could print matching markers.

Local context-aware mutation is the project direction. Instance synthesis is the initial observation experiment, and the final Lean target remains open. On the three fixed sites the original 12B instruction produced 23 eligible replies in 30 requests. Lean accepted 20, including ten copies of the same changed alias body. The plain-Lean wording produced 30 replies without Markdown, all containing the enclosing declaration. Appending only the backtick restriction to the original instruction produced 30 eligible replies. Lean accepted 21. Eleven changed the source and still exercised the seed query, comprising one field edit repeated ten times and one binder edit.

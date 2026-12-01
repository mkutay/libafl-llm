# Differential kernel calibration

This is a bounded feasibility study over identical exported declaration environments. It tests checker adapters and repeatable component measurements before a local-mutation comparison. Cases are deterministic and hand-authored; there is no LLM sampling, adaptive search or coverage-based corpus admission.

## Toolchain

Use the official Lean **4.36.0** distribution, revision `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`. Its `bin/` must contain `lean`, `leanexport`, `leanchecker` and `con-leche`. The latter is an additional diagnostic reference; the primary comparison is official Lean against Nanoda.

The [adapter](nanoda-adapter/src/main.rs) pins Nanoda `7aa17cf6d5aca6a298db935f5a317076db2d1e25` through its own manifest and lockfile. It separates configuration/parsing from checking and catches unwinding panics at those boundaries. It preserves Nanoda's release settings (`opt-level=3`, overflow checks, LTO). The main crate does not link to Nanoda.

From `experiments/kernel-pilot/nanoda-adapter/`, build with:

```sh
LLVM_PROFILE_FILE=/tmp/ind-prj-nanoda-build-%p.profraw \
RUSTFLAGS='-C instrument-coverage' CARGO_TARGET_DIR=target-coverage \
cargo build --release --locked
```

Use `--offline` when dependencies are cached. The writable build-time profile path is for instrumented host tools; experiment profiles have separate per-input paths. For verdicts alone, an ordinary `cargo build --release --locked` works with `--profiles false` and the `target/release/` adapter.

Coverage conversion requires Rust's matching `llvm-tools` component. Locate `llvm-cov` and `llvm-profdata` below the active Rust sysroot, in `lib/rustlib/<host>/bin/`. Use the tools matching the compiler that built the adapter. The pilot was tested with Rust 1.98.1 and LLVM 22.1.8 on macOS arm64. See the [Rust instrumentation documentation](https://doc.rust-lang.org/rustc/instrument-coverage.html).

## Domain and controls

[Seeds.lean](Seeds.lean) contains seven small closed declarations: natural and universe-polymorphic identity, equality reflexivity, dependent lets and conversion, a structure projection and a natural-number recursor. The exporter includes their dependencies and a definition of the deliberately false equality used for a negative control. No exported axiom declarations are permitted. The [seed export snapshot](seed.ndjson), format 3.1.0, was accepted by all three checkers and supports offline regression tests. Live runs always compile and export the source again.

Every case retains this entire environment. Mutations happen after export, so invalid terms can reach checking without elaboration filtering them out. New expressions are interned, earlier expression references remain valid and edited declarations move after their new expressions.

With the default depth 8:

| Controls | Case opportunities | Expected result |
| --- | ---: | --- |
| Seed, binder alpha renaming, reversal of seven independent declarations | 3 | Accept |
| Identity application, typed let and alternating wrappers; depths 1 and 8 at seven values | 42 | Accept |
| Loose bound variable, application of zero as a function, zero at a mismatching declared type | 21 | Refuse during checking |
| Original reflexivity proof at the false equality's type | 1 | Refuse during checking |
| Valid metadata followed by malformed JSON | 1 | Parsing failure |

There are 68 cases but 61 distinct export byte strings: the depth-1 mixed and beta cases coincide. Counts are calibration opportunities, not independent programs or estimates of generator acceptance. Depth is configurable from 1 to 64; depth 1 omits duplicate depth entries. Every mutation starts from the same seed export. All seven declarations remain in every case, so shared background checking can mask the marginal coverage of one edited term.

The supported domain is this calibrated fixture and its generated controls. This does not establish support for arbitrary Lean exports, inductive mutations, quotient encodings or optional axioms. No full dependency slicer or general de Bruijn-index mutator is implemented.

## Run and verify

From the crate root:

```sh
cargo run --locked -- kernel-pilot \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/kernel-pilot/nanoda-adapter/target-coverage/release/nanoda-probe \
  --output-dir runs/kernel-calibrated \
  --depth 8 --repeats 2 --timeout-ms 10000 --profiles true
```

The output directory must be new. Every case/repeat launches all three checkers in fresh processes, giving each the exact same input bytes. Nanoda uses one checking worker, a 32 MiB worker stack, natural/string extensions and an empty axiom allowlist with hard errors for unpermitted axioms. The deadline bounds the direct child. There is no total memory or output-size limit, and descendant lifetime limits are not implemented.

The run saves setup/version records, executable and implementation hashes, original export, mutation plan, complete case files, Nanoda configuration and raw per-process outcomes. An atomically replaced index binds observations by SHA-256. Each Nanoda observation also binds its config and, when enabled, its raw profile. An interrupted matrix remains partial; offline verification requires every planned observation, with no duplicates or extras.

Acceptance needs both the expected exit status and checker acceptance evidence. Official rejection and con-leche's `invalid` diagnostic are semantic refusals. Nanoda asserts on failed judgments: its `checking_panic` is retained as a separate refusal mechanism for these known-invalid controls, with original stderr. Parser/setup failures, parser panics, unsupported inputs, declined inputs, signals, deadlines and runner errors are distinct outcomes and cannot satisfy a kernel negative control. Investigate them before reporting a defect. The semantic disagreement field compares explicit acceptance and rejection; the broader acceptance/refusal field also catches acceptance opposite a panic or operational failure. Both are reported.

`kernel-analyze --input-dir runs/kernel-calibrated` regenerates and verifies every input and checks the observation/config/profile hashes without launching any process. Exit status 2 indicates failed predictions, missing evidence or integrity/configuration errors. V1 archives from the initial pilot remain readable: their lone-brace parser control fails its original prediction because official Lean discards the first metadata line. V2 puts malformed JSON in the body and preserves that earlier failure rather than revising its archived prediction.

## Selected implementation coverage

```sh
cargo run --locked -- kernel-coverage \
  --input-dir runs/kernel-calibrated \
  --llvm-bin /absolute/path/to/rust/llvm-tools/bin \
  --output-dir runs/kernel-coverage
```

This needs at least two profiled repeats. It launches no checkers. For each profile it runs `llvm-profdata merge`, `llvm-cov export` and a mapping-diagnostic dump. It verifies the instrumented binary's hash before conversion. A compatible interrupted conversion can be resumed with the same command; indexed records and source snapshots must match. Failures leave partial evidence for diagnosis.

The metric is **executed LLVM code regions** in Nanoda `tc.rs`, `inductive.rs` and `quot.rs`, identified by function, filename and start/end source coordinates. Include LLVM region kind 0 with a positive count; exclude expansion, skipped and gap regions. Source snapshots and a sorted region catalog are saved. The report compares each input's reached regions and counters across repeats, the valid and invalid unions, and the marginal regions beyond the complete seed. A malformed-body control must reach zero selected checking regions.

This is partial implementation coverage. It excludes the export parser, adapter, general helpers and dependencies; it is neither full kernel coverage nor LLVM branch coverage. It measures Nanoda only. All declarations and dependencies are rechecked, so these are per-input environments rather than coverage attributed exclusively to a target declaration. More wrapper depth can change work without adding a new region.

On the tested toolchain, LLVM reports mismatched mappings for some excluded hashbrown, indexmap and memchr functions. Each warning must be accounted for by its diagnostic dump. Nanoda or unknown mismatches stop analysis. Selected function records, full stderr, the unfiltered JSON stdout digest and tool metadata are preserved; unrelated function records and the diagnostic dump's unused stdout are omitted. This does not reconstruct omitted dependency coverage.

Offline replay needs the saved matrix and coverage directory, with no installed checker or LLVM tools:

```sh
cargo run --locked -- kernel-coverage-analyze \
  --input-dir runs/kernel-calibrated --coverage-dir runs/kernel-coverage
```

It verifies input/observation bindings, raw profiles, indexed tool outputs and source snapshots, then regenerates `regions.json` and `report.json`. The coverage report is separate from the verdict report, whose `native_coverage_measured` field remains false. Tool execution counts in the coverage report cover indexed commands and version queries; failed unindexed attempts must be recorded separately in the experiment log.

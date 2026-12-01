# Nanoda adapter and coverage toolchain

This guide covers the pinned Nanoda adapter, the Lean and LLVM tools used by the Arena checker study, and selected Nanoda coverage. The former fixed seven-declaration pilot and its Lean source fixtures were removed; commit `da3a3d1` contains them.

## Toolchain

Use the official Lean **4.36.0** distribution, revision `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9`. Its `bin/` must contain `lean`, `leanchecker` and `con-leche`. The latter is an additional diagnostic reference; the primary comparison is official Lean against Nanoda.

The [adapter](src/main.rs) pins Nanoda `7aa17cf6d5aca6a298db935f5a317076db2d1e25` through its own manifest and lockfile. It separates configuration/parsing from checking and catches unwinding panics at those boundaries. It preserves Nanoda's release settings (`opt-level=3`, overflow checks, LTO). The main crate does not link to Nanoda.

From `experiments/nanoda-adapter/`, build with:

```sh
LLVM_PROFILE_FILE=/tmp/ind-prj-nanoda-build-%p.profraw \
RUSTFLAGS='-C instrument-coverage' CARGO_TARGET_DIR=target-coverage \
cargo build --release --locked
```

Use `--offline` when dependencies are cached. The writable build-time profile path is for instrumented host tools; experiment profiles have separate per-input paths. For verdicts alone, an ordinary `cargo build --release --locked` works with `--profiles false` and the `target/release/` adapter.

Coverage conversion requires Rust's matching `llvm-tools` component. Locate `llvm-cov` and `llvm-profdata` below the active Rust sysroot, in `lib/rustlib/<host>/bin/`. Use the tools matching the compiler that built the adapter. Measured runs used Rust 1.98.1 and LLVM 22.1.8 on macOS arm64. See the [Rust instrumentation documentation](https://doc.rust-lang.org/rustc/instrument-coverage.html).

## Selected implementation coverage

```sh
cargo run --locked -- kernel-coverage \
  --input-dir runs/arena-mutated \
  --llvm-bin /absolute/path/to/rust/llvm-tools/bin \
  --output-dir runs/arena-mutated-coverage
```

This needs at least two profiled repeats. It launches no checkers. For each profile it runs `llvm-profdata merge`, `llvm-cov export` and a mapping-diagnostic dump. It verifies the instrumented binary's hash before conversion. A compatible interrupted conversion can be resumed with the same command; indexed records and source snapshots must match. Failures leave partial evidence for diagnosis.

The metric is **executed LLVM code regions** in Nanoda `tc.rs`, `inductive.rs` and `quot.rs`, identified by function, filename and start/end source coordinates. Include LLVM region kind 0 with a positive count; exclude expansion, skipped and gap regions. Source snapshots and a sorted region catalog are saved. The report compares each input's reached regions and counters across repeats, the valid and invalid unions, and the marginal regions beyond the common baseline of original parents and controls. A malformed-body control must reach zero selected checking regions.

This is partial implementation coverage. It excludes the export parser, adapter, general helpers and dependencies; it is neither full kernel coverage nor LLVM branch coverage. It measures Nanoda only. All declarations and dependencies are rechecked, so these are per-input environments rather than coverage attributed exclusively to a target declaration. More wrapper depth can change work without adding a new region.

On the tested toolchain, LLVM reports mismatched mappings for some excluded hashbrown, indexmap and memchr functions. Each warning must be accounted for by its diagnostic dump. Nanoda or unknown mismatches stop analysis. Selected function records, full stderr, the unfiltered JSON stdout digest and tool metadata are preserved; unrelated function records and the diagnostic dump's unused stdout are omitted. This does not reconstruct omitted dependency coverage.

Offline replay needs the saved archive and coverage directory, with no installed checker or LLVM tools:

```sh
cargo run --locked -- kernel-coverage-analyze \
  --input-dir runs/arena-mutated --coverage-dir runs/arena-mutated-coverage
```

It verifies input/observation bindings, raw profiles, indexed tool outputs and source snapshots, then regenerates `regions.json` and `report.json`. The coverage report is separate from the verdict report, whose `native_coverage_measured` field remains false. Tool execution counts in the coverage report cover indexed commands and version queries; failed unindexed attempts must be recorded separately in the experiment log.

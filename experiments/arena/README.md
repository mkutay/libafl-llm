# Kernel Arena corpus and local mutations

The initial generation is the existing [Lean Kernel Arena](https://arena.lean-lang.org/) corpus. Models can mutate selected seeds later. Acquisition preserves exact exported environments and their provenance without rebuilding upstream proofs or executing downloaded scripts. The separate calibration and mutation commands below run local checkers; none of these commands requests an LLM.

## Fetch and select

From the crate root:

```sh
cargo run --locked -- arena fetch --output-dir runs/arena
cargo run --locked -- arena seeds \
  --input-dir runs/arena --group tutorial --output runs/arena/tutorial-seeds.json
```

The fetch directory must be new; seed-selection output must be a new file with an existing parent directory. Fetch needs `curl` on `PATH` with HTTPS support. Import, verification and selection need no network, Python, Git, Lean, LLVM or model installation. First Cargo builds need dependency access unless cached.

`fetch` reads `<base-url>/results.json`, obtains its full Arena Git revision, then downloads the published `lean-arena-tests.tar.gz` and the source archive at that exact revision from GitHub. `--base-url HTTPS_DIRECTORY` selects another compatible distribution (default `https://arena.lean-lang.org/`). The importer requires the current metadata fields, including per-test byte size and SHA-256; distributions without them fail clearly. To reject an unexpected update of the live site:

```sh
cargo run --locked -- arena fetch \
  --revision e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b \
  --output-dir runs/arena-pinned
```

The live site changes. For exact offline reproduction, retain the downloaded artifacts and use `arena import`, rather than assuming a live URL will always serve an earlier snapshot.

Each published export must match its metadata's SHA-256, size and `good/` or `bad/` outcome bucket. A wrong/mixed export fails the import. Exact static `.ndjson` copies in the pinned source can recover additional cases by SHA-256 and size, including some omitted `either` cases. Every metadata row remains in the manifest, even when no export is distributed. Files above Arena's 10 MiB bundle limit and other undistributed cases have separate availability states. Missing generated cases are not rebuilt silently.

## Output

| Path | Contents |
| --- | --- |
| `downloads/results.json` | Full unmodified upstream metadata/results |
| `downloads/tests.tar.gz`, `downloads/source.tar.gz` | Original published test archive and pinned repository archive |
| `downloads/*.download.json` | Transport receipts for network acquisition; retained on a download failure |
| `source/` | Arena source snapshot, including its test definitions, tutorial generator and license |
| `inputs/<upstream-name>.ndjson` | Exact verified exported inputs, kept in one tree with original names |
| `corpus.json` | All test metadata, expectations, roles, availability, source links, artifact hashes and source-file inventory |
| `seeds.json` | Conservative candidates for local calibration and subsequent mutation |
| `provenance.json` | Importer/lockfile hashes and creation time |
| `report.json` | Verified counts and explicit statement that local checking has not run |
| `tutorial-seeds.json` | Optional frozen group selection bound to corpus/seed-manifest hashes |

The pinned source is an unpacked source snapshot with regular files, not a Git history or an installed Arena environment. File contents are preserved; executable permissions and upstream dependencies are not installed. It can be inspected or used as source for a separately configured upstream build.

Current acquisition limits are 64 MiB per compressed/downloaded artifact, 16 MiB per regular file, 256 MiB expanded per archive and 50,000 archive entries. Archives with traversal, duplicate paths, links, special files or corrupt compression fail. The importer consumes the gzip trailer, too. HTTPS requests allow 10 seconds to connect and 60 seconds per download. Partial outputs remain for diagnosis; an incomplete import has no valid completed manifests and requires a fresh output directory for another attempt.

## Labels, assumptions and mutation

`corpus.json` keeps three separate original roles:

- `seed`: upstream expected acceptance.
- `negative_control`: upstream expected rejection.
- `exploratory`: upstream outcome `either`, with no definite acceptance oracle.

The default `seeds.json` policy additionally requires readable export metadata with format 3.1.0 and zero exported axiom declarations. Other accepted exports remain available in the corpus. This is a conservative syntactic selection for the current pilot, not a proof of validity, implementation compatibility, complete axiom analysis or coverage of all assumptions in Lean's theory.

Each selected seed has `local_calibration: pending` and `mutant_expected: null`. Export metadata preserves the original Lean revision/version rather than rewriting it to the local installation. Recheck originals with the intended checker revisions, axiom policy and resource limits before mutation. Keep unsupported inputs, parser failures, checking panics and timeouts separate from semantic rejection. Existing Arena checker results are contextual evidence and do not replace that local calibration.

`arena seeds --group PREFIX` selects a name prefix such as `tutorial` or `bugs`; omitting `--group` selects the full conservative pool. A selection is immutable by this command and records the parent corpus and seed-manifest hashes. It cannot be written inside the managed `inputs/`, `source/` or `downloads/` trees. Empty selections fail.

Mutation records identify the Arena revision, parent test/input hash, edit site, replacement and actual checker outcomes in a separate run. A mutated positive seed can become invalid; a mutated negative control can become valid. The upstream label applies only to the original bytes. Preserve the downloaded inputs and their labels throughout mutation. `arena check` and `arena mutate` consume the verified corpus through the shared checker-study runner in [`src/arena/study.rs`](../../src/arena/study.rs). The former fixed `kernel-pilot` catalog was removed; commit `da3a3d1` contains it.

## Calibrate the selected parents

Install Lean **4.36.0** at revision `611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9` and build the pinned [Nanoda adapter](../nanoda-adapter/README.md). `leanchecker` and `con-leche` must be beside the supplied `lean` executable. For measured coverage, use the guide's instrumented Nanoda build and matching LLVM tools.

```sh
cargo run --locked -- arena check \
  --input-dir runs/arena --selection runs/arena/tutorial-seeds.json \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/nanoda-adapter/target-coverage/release/nanoda-probe \
  --output-dir runs/arena-calibration --repeats 2 --timeout-ms 10000 --profiles true
```

The selection is regenerated from its corpus and conservative policy before use. Edited selections, input hashes, revisions or policies fail verification. The current calibration adds six axiom-free tutorial negatives (`002_badDef`, `009_forallSortBad`, `010_nonTypeType`, `012_nonPropThm`, `014_selfProof`, `019_tut06_bad01`) and a valid-header/malformed-body control. A distribution missing these controls fails clearly. The frozen 90-tutorial selection therefore requires 97 × 3 × 2 = 582 checker processes, plus two version queries.

Each checker receives identical export bytes in a fresh process. Nanoda has an empty permitted-axiom list, hard errors for other axioms, natural/string extensions, one thread and a 32 MiB thread stack. Con-leche uses `--verified --jobs=1`. Defaults are two repeats, a 10-second direct-child deadline and Nanoda profiles; repeats must be 1–8. Use `--profiles false` for verdict-only collection. This inherits the executor's limits: output size and descendant lifetimes are unbounded; the stack setting is not a total-memory cap.

`plan.json` freezes cases, original provenance, binary hashes, expectations and limits. Each case has its own `cases/ID/input.ndjson`, Nanoda config and optional profiles. `observations/` contains every process outcome, bound by `index.json`; the index is updated after each process. `report.json` lists operational outcomes, repeated verdicts, disagreements and parents accepted everywhere. It does not rewrite the import's `local_calibration: pending`; readiness belongs to this particular study configuration.

## Freeze and run structured local edits

```sh
cargo run --locked -- arena mutation-plan \
  --baseline runs/arena-calibration --max-sites 12 --output runs/arena-local-plan.json
cargo run --locked -- arena mutate \
  --baseline runs/arena-calibration --plan runs/arena-local-plan.json \
  --lean /absolute/path/to/lean-4.36.0/bin/lean \
  --nanoda experiments/nanoda-adapter/target-coverage/release/nanoda-probe \
  --output-dir runs/arena-mutated --repeats 2 --timeout-ms 10000 --profiles true
```

The baseline must pass its calibration checks. Planning runs no checkers, accepts only parents calibrated in that archive, and requires a new output file. It selects at most one site per parent: prefer an explicit let value, otherwise choose a deep lambda body paired with the declaration's forall type. Parents are ordered by let preference, decreasing binder depth and case ID; `--max-sites` defaults to 12 and permits 1–128. Unsupported parents and the total eligible-parent count are recorded. This traverses leading lambdas and let values; it does not infer arbitrary internal types or reach every recursor motive/branch.

Each site tries `(fun x : A => x) t` and `let x : A := t; x`, predicted to preserve acceptance, and up to two replacements by existing in-scope bound variables. Variable replacements have **no predicted verdict**. All proposed opportunities, including unchanged and duplicate results, are recorded. The depth-zero let site has no variable opportunities. The saved proposal binds baseline plan/index hashes, selected paths, expected type IDs, scope depths, parent hashes, operators and resulting input hashes. Mutation regenerates the exact proposal before running any checker.

Only the final ordinary declaration's value can change. Earlier export bytes, declaration type, dependencies, axioms and original expression indices stay fixed. The mutator appends interned expression nodes and reconstructs ancestors by copy-on-write; it never edits a shared original node in place. The beta argument and let value retain their original scope. Selected originals and the same seven controls are rechecked alongside the mutants. This is a finite deterministic baseline, not an adaptive LibAFL campaign or corpus-admission policy.

All checker outcomes remain separate. A null expectation stays null after checking; refusal does not become a successful prediction after the fact. `checks_passed` covers calibration predictions, operational failures, profile completeness and verdict repeatability. Read `accept_refuse_disagreements` and per-row `triage_required` separately: agreement is not a soundness proof and disagreement needs attribution. Nanoda checking-stage panics remain distinct from explicit rejection; invalid typing can trigger assertions.

<a id="calibrate-internal-reflexivity-witnesses"></a>

## Replay archived fixed-site studies

The completed Boolean/list calibration, bounded combination batch and product/number calibration remain available for offline analysis. Their original [Boolean/list](witnesses-v1.json) and [product/number](witnesses-product-number-v1.json) fixtures describe the fixed occurrences and recipes. The former live collection commands were removed after the studies completed.

The [archive registry](archived-studies-v1.json) binds the three original plan hashes. `arena analyze` checks those exact plans, reconstructs each saved edit and checks every recorded term and disposition in the frozen combination ledger. The plan hash binds the ledger's inventory; the former grammar generator is not re-enumerated. Replay verifies the original telescope, scope and expression references against the parent bytes. `kernel-coverage-analyze` reproduces the accepted direct/computed pair differences in the saved reports. This compatibility path recognizes the three registered archives, not independently created runs of the former commands.

```sh
cargo run --locked -- arena analyze --input-dir runs/archived-calibration
cargo run --locked -- kernel-coverage-analyze \
  --input-dir runs/archived-calibration --coverage-dir runs/archived-coverage
```

## Measure and replay

```sh
cargo run --locked -- kernel-coverage \
  --input-dir runs/arena-mutated \
  --llvm-bin /absolute/path/to/matching/rust/llvm-tools/bin \
  --output-dir runs/arena-mutated-coverage
cargo run --locked -- arena analyze --input-dir runs/arena-calibration
cargo run --locked -- arena analyze --input-dir runs/arena-mutated
cargo run --locked -- kernel-coverage-analyze \
  --input-dir runs/arena-mutated --coverage-dir runs/arena-mutated-coverage
```

Coverage conversion runs LLVM tools on saved, hash-bound profiles, with no new checker processes. It requires at least two profiled repeats and the original instrumented Nanoda binary. It measures kind-0 code regions in `tc.rs`, `inductive.rs` and `quot.rs`, excluding parsing, adapter and other helper code. The study report uses the union of all selected original parents and common controls as `baseline_regions`; accepted/refused unions use actual Nanoda outcomes, including unknown-mutant refusals. A checking panic is not thereby classified as a semantic defect. Repeatability requires both identical reached sets and identical counter maps. Mapping warnings must be attributable to excluded dependencies.

Both analysis commands run offline without checker binaries or LLVM tools. They validate bound records, inputs, configs and profiles; mutation replay also regenerates each local transformation from its saved parent. Missing/tampered evidence fails verification. Run output directories must be new; a partial checker run remains diagnostic evidence and is not silently resumed. Coverage conversion alone can resume a compatible partial archive. The separate coverage report is required for a coverage claim; the verdict report always has `native_coverage_measured: false`.

## Offline import and verification

Import previously acquired files without network access:

```sh
cargo run --locked -- arena import \
  --results /path/to/results.json \
  --tests-archive /path/to/lean-arena-tests.tar.gz \
  --source-archive /path/to/pinned-arena-source.tar.gz \
  --output-dir runs/arena-offline
```

Verify a saved corpus:

```sh
cargo run --locked -- arena verify --input-dir runs/arena
```

Verification reconstructs the manifests from all three raw artifacts, rechecks the published input hashes, compares manifests, and verifies the exact source/input file inventories, including changed or extra files and symlinks. It regenerates only the derived `report.json`, with deterministic output. Acquisition receipts and creation-time provenance are informational; verification binds corpus contents to the saved raw artifacts, not to an external signature. CLI exit status 2 indicates failed downloads, integrity checks or invalid configuration.

The integration tests construct small synthetic archives locally. They cover source recovery, conservative selection, unknown mutant expectations, mixed snapshots, label mismatch, corrupt compression, path/link rejection, modified/extra files, offline CLI use and non-overwriting group selection. No Lean semantics are asserted by those transport fixtures.

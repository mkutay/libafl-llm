# Standalone Lean inputs

Each file is a separate program for the Lean nightly that [lean-toolchain](../lean-toolchain) names. Names can recur across files.
The [command line](../README.md#run) loads these files through the manifests below.
Lean generates the checker exports at run time.

Most sources are adapted from [Lean Kernel Arena at d39766b](https://github.com/leanprover/lean-kernel-arena/tree/d39766b27adcae3380009247bfdb85255e876d3b).
The files in [lean-tests](lean-tests/) are unchanged copies of tests from
[Lean at nightly-2026-12-25](https://github.com/leanprover/lean4/tree/33d75f63a2f8574414ef1960563242930c45438f/tests/elab).
Both are under the [Apache 2.0 license](LICENSE). Each manifest records the upstream
revision and the SHA-256 of each local file.

| Manifest | Contents | Expected official kernel verdict |
| --- | --- | --- |
| [seeds.json](seeds.json) | 91 tutorials, 97 tests of the kernel changes in Lean 4.38, 45 performance tests, 16 other tests and 4 bugs | Accept |
| [renovation-binders.json](renovation-binders.json) | The 67 of those tests of Lean 4.38 that have a site with a binder in scope | Accept |
| [lean-tests.json](lean-tests.json) | 1,479 of Lean's own tests: all that import only `Init`, run no code, have at most 4,000 bytes and declare something with a site | Accept |
| [lean-tests-growth.json](lean-tests-growth.json) | 60 of those, drawn at random from the ones that no model had seen, for the confirmation with corpus growth | Accept |
| [controls.json](controls.json) | 6 negative controls | Reject |

## How the files were adapted

- The [tutorial](https://github.com/leanprover/lean-kernel-arena/blob/d39766b27adcae3380009247bfdb85255e876d3b/tutorial/Tutorial.lean)
  is split by test, with local prerequisites repeated as needed. Ordinary Lean
  declarations replace Arena commands where possible. Some tests use
  `Lean.addDecl` to preserve explicit kernel expressions or unused universe parameters.
  Tutorials 083–086 define local projections because `Init` already supplies the
  original names.
- The [renovation](https://github.com/leanprover/lean-kernel-arena/blob/d39766b27adcae3380009247bfdb85255e876d3b/renovation/Renovation.lean)
  covers what Lean 4.38 changed in the kernel, above all the flags that every
  inductive type now has, such as `isK` and `hasEta`. It is split in the same way.
  `Lean.addDecl` declares the 23 types whose flags the `inductive` command would not
  choose.
- The [performance tests](perf/) retain their upstream sources except for
  [level-max-imax](perf/level-max-imax.lean) and the two `shared-type` files, which
  keep their helper definitions out of the export. `discarded-argument-chain` is
  left out because the official kernel does not finish it within 30 seconds.
- Five of the [other tests](other/) split Arena’s `nat-lit-arith.lean` and
  `nat-lit-open.lean`.
  [proof-param-ok](other/proof-param-ok.lean) and
  [nat-log2-not-native](bugs/nat-log2-not-native.lean) reconstruct export fixtures.
  The latter imports only `Init.Core` to supply its own `Nat.log2`.
- The dumps of whole libraries and the tests of how an export escapes its strings
  have no local source declaration to test.

Some inputs use `debug.skipKernelTC`, including all six [controls](controls/).
Successful elaboration alone cannot establish a verdict. Export the file’s
declarations with their dependencies and check the export separately.
The expected verdicts apply only to the original inputs. A mutant’s verdict
is unknown until observed.

# Standalone Lean inputs

Each file is a separate program for the Lean nightly that [lean-toolchain](../lean-toolchain) names. Names can recur across files.
The [command line](../README.md#run) loads these files through the manifests below.
Lean generates the checker exports at run time.

Most sources are adapted from [Lean Kernel Arena at 4cdd4fc](https://github.com/leanprover/lean-kernel-arena/tree/4cdd4fc1392f392e7fa78857f8c945320adaf4dd).
The files in [lean-tests](lean-tests/) are unchanged copies of tests from
[Lean at v4.38.0-rc2](https://github.com/leanprover/lean4/tree/f0762daa887268d43a6198ba4c4eed7f8e3ad59b/tests/elab).
Both are under the [Apache 2.0 license](LICENSE). Each manifest records the upstream
revision and the SHA-256 of each local file.

| Manifest | Contents | Expected official kernel verdict |
| --- | --- | --- |
| [seeds.json](seeds.json) | 91 tutorials, 97 tests of the kernel changes in Lean 4.38, 45 performance tests, 14 other tests and 4 bugs | Accept |
| [renovation-binders.json](renovation-binders.json) | The 67 of those tests of Lean 4.38 that have a site with a binder in scope | Accept |
| [lean-tests.json](lean-tests.json) | 200 of Lean's own tests, drawn at random from those that import only `Init`, run no code and have at most 4,000 bytes | Accept |
| [controls.json](controls.json) | 6 negative controls | Reject |

## How the files were adapted

- The [tutorial](https://github.com/leanprover/lean-kernel-arena/blob/4cdd4fc1392f392e7fa78857f8c945320adaf4dd/tutorial/Tutorial.lean)
  is split by test, with local prerequisites repeated as needed. Ordinary Lean
  declarations replace Arena commands where possible. Some tests use
  `Lean.addDecl` to preserve explicit kernel expressions or unused universe parameters.
  Tutorials 083–086 define local projections because `Init` already supplies the
  original names.
- The [renovation](https://github.com/leanprover/lean-kernel-arena/blob/4cdd4fc1392f392e7fa78857f8c945320adaf4dd/renovation/Renovation.lean)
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

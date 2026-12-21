# Standalone Lean inputs

Each file is a separate Lean 4.36.0 program. Names can recur across files.
The [command line](../README.md#run) loads these files through the manifests below.
Lean generates the checker exports at run time.

The sources are adapted from [Lean Kernel Arena at e38a7d3](https://github.com/leanprover/lean-kernel-arena/tree/e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b)
under the [Apache 2.0 license](LICENSE). Each manifest records the upstream revision
and the SHA-256 of each local file.

| Manifest | Contents | Expected official kernel verdict |
| --- | --- | --- |
| [seeds.json](seeds.json) | 94 tutorials, 36 performance tests, 3 bugs, 3 arithmetic tests and 1 corner case | Accept |
| [controls.json](controls.json) | 6 negative controls | Reject |

## How the files were adapted

- The [tutorial](https://github.com/leanprover/lean-kernel-arena/blob/e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b/tutorial/Tutorial.lean)
  is split by test, with local prerequisites repeated as needed. Ordinary Lean
  declarations replace Arena commands where possible. Some tests use
  `Lean.addDecl` to preserve explicit kernel expressions or unused universe parameters.
  Tutorials 083–086 define local projections because `Init` already supplies the
  original names.
- The [performance tests](perf/) retain their upstream sources except for
  [proj-app-lazy-delta](perf/proj-app-lazy-delta.lean), which builds its theorem
  in `run_cmd` so the exported declarations do not include the helper elaborator.
- The three [arithmetic tests](other/) split Arena’s `nat-lit-arith.lean`.
  [proof-param-ok](corner-cases/proof-param-ok.lean) and
  [nat-log2-not-native](bugs/nat-log2-not-native.lean) reconstruct export fixtures.
  The latter imports only `Init.Core` to supply its own `Nat.log2`.
- The whole-prelude dump and the two tests of export row numbering have no
  corresponding local source declaration to test.

Some inputs use `debug.skipKernelTC`, including all six [controls](controls/).
Successful elaboration alone cannot establish a verdict. Export the file’s
declarations with their dependencies and check the export separately.
The expected verdicts apply only to the original inputs. A mutant’s verdict
is unknown until observed.

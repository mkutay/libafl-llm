# Arena corpus

`corpus/` is an unpacked copy of [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena) at revision `e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b`, so runs need no download.

- `inputs/`: the 242 exported tests that Arena distributes, as Lean export format 3.1.0. Ten large tests and 26 undistributed ones of the 278 in the catalog are missing.
- `source/`: the Arena source at that revision (Apache-2.0; see `source/LICENSE`).
- `corpus.json`: the catalog built from Arena's results metadata. For each test it records the expected outcome (`accept`, `reject` or `either`), size and SHA-256, whether the export is available, its format and axioms, and whether it is a seed candidate.
- `provenance.json`: the download receipts.

A *seed candidate* is a test that Arena expects to be accepted and whose export has format 3.1.0 and no axioms. That gives 122 candidates, 90 of them tutorials. This syntactic selection is not a full analysis of assumptions. An Arena label applies only to the original export.

The downloader writes [seeds.json](corpus/inputs/seeds.json) and [controls.json](corpus/inputs/controls.json) beside the exports. Each manifest pins the upstream revision and the SHA-256 of each listed file. The fuzzer reads these two lists independently and checks the selected files against their hashes. The full catalog is only needed to inspect the source data.

## Refreshing the corpus

[`download.py`](download.py) fetches Arena's results, export bundle and matching source into memory and checks their paths, sizes, hashes and labels. It then writes the unpacked files to a new directory. It never runs upstream scripts, and it uses only the Python standard library. Use [uv](https://docs.astral.sh/uv/):

```sh
uv run --locked --project arena python arena/download.py --output runs/arena-refresh
```

Pass `--revision FULL_GIT_SHA` to require a revision and `--base-url HTTPS_DIRECTORY` for a compatible mirror. The live site serves its latest snapshot, which may be newer than the vendored revision.

To develop the downloader, run these in `arena/`:

```sh
uv sync --locked
uv run --locked ruff check . && uv run --locked ruff format --check . && uv run --locked ty check
```

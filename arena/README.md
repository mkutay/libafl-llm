# Lean Kernel Arena exports

The [Lean Kernel Arena contributors](https://github.com/leanprover/lean-kernel-arena/tree/e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b) publish these inputs under the [Apache 2.0 license](LICENSE). The vendored revision is `e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b`. For the corresponding Lean code, see the [tutorial](https://github.com/leanprover/lean-kernel-arena/blob/e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b/tutorial/Tutorial.lean) and [test sources](https://github.com/leanprover/lean-kernel-arena/tree/e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b/tests).

[The published bundle](corpus/inputs/) contains 238 exports. Each list pins a revision and a SHA-256 hash for each file.

- [seeds.json](corpus/inputs/seeds.json) selects 122 candidates, including 90 tutorials. Arena expects acceptance, the export format is 3.1.0 and there are no axiom declarations. Calibration still requires an editable site and acceptance by all configured checkers.
- [controls.json](corpus/inputs/controls.json) selects six rejection fixtures independently of the seeds.
- [provenance.json](corpus/provenance.json) records the hashes of the two downloads and Arena's expectations for the original exports. Mutants have no expected verdict.

The [four additional exports](extra/either.json) come from the pinned [corner cases](https://github.com/leanprover/lean-kernel-arena/tree/e38a7d3fe9c8bfb9ce98d202a4d4448b1c624b4b/tests/corner-cases). Arena allows either verdict for these. They live outside the published bundle and stay separate during refreshes.

## Refresh

From the repository root, write a fresh copy to a new directory with Python 3.9 or newer. The script uses the standard library.

```sh
python3 arena/download.py --output runs/arena-refresh
```

The downloader reads [results.json](https://arena.lean-lang.org/results.json) and [the export bundle](https://arena.lean-lang.org/lean-arena-tests.tar.gz). It checks each file's label, size and SHA-256 and copies its bytes unchanged. Use `--revision FULL_GIT_SHA` to refuse a different revision. The live site serves its latest snapshot. A compatible mirror can be selected with `--base-url HTTPS_DIRECTORY`.

Compare the new manifests and provenance with `arena/corpus/` before replacing that directory. The Rust test checks the manifests against provenance and verifies the listed exports. To try the refreshed tutorials with the [fuzz command](../README.md#run), add these flags together.

```sh
--seeds runs/arena-refresh/inputs/seeds.json --group tutorial/ \
--controls runs/arena-refresh/inputs/controls.json
```

For offline tests, run `python3 -m unittest discover -s arena`. For lint and type checks, run `uv run --locked ruff check .`, `uv run --locked ruff format --check .` and `uv run --locked ty check` from `arena/`.

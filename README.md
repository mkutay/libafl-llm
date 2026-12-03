# libafl-llm

Local, context-aware LLM fuzzing of the Lean kernel, written in Rust with [LibAFL](https://github.com/AFLplusplus/LibAFL).

Each request replaces one local subterm of an exported Lean declaration. The replacement comes from a random sampler or from [Gemma 4](https://ollama.com/library/gemma4) running locally under [Ollama](https://ollama.com/). The model sees either the original subterm or, in addition, its expected type, the binders in scope and the types of the constants it uses. Every new export is checked by the official Lean kernel, [Nanoda](https://github.com/ammkrn/nanoda_lib) and con-leche, and the official kernel's region coverage is measured. The starting exports come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena) and are vendored in [`arena/`](arena/README.md).

The question is whether local context improves mutation per unit of inference cost. The three arms share one edit grammar and one request budget:

| Arm | Replacement chosen by | Model sees |
| --- | --- | --- |
| `random` | uniform random recipe | nothing |
| `minimal` | Gemma 4 | the original subterm |
| `typed` | Gemma 4 | the original subterm, expected type, binders in scope, types of its constants |

## Setup

Install Rust 1.93.1 or newer on Unix. The official kernel comes from Lean **4.36.0 with kernel coverage**: the `kernel-coverage` branch of [mkutay/lean4](https://github.com/mkutay/lean4) at `01f3bab5ca0e45ab5f2f5b599a70fcf99d698d11`, which adds the `KERNEL_COVERAGE` build option and `leanchecker --brief-errors` to v4.36.0. Build it with Clang, including con-leche:

```sh
git clone --branch kernel-coverage https://github.com/mkutay/lean4
cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON
make -C lean4/build/release -j"$(nproc || sysctl -n hw.logicalcpu)"
make -C lean4/build/release/stage1 con-leche
```

`lean4/build/release/stage1/bin/` then holds `lean`, `leanchecker` and `con-leche`. The coverage tools are the `llvm-profdata` and `llvm-cov` that match that Clang; on macOS they are in `$(dirname "$(xcrun --find llvm-cov)")`. Build the pinned Nanoda adapter ([guide](nanoda/README.md)) and, for the model arms, install Ollama:

```sh
cargo build --release --locked
(cd nanoda && cargo build --release --locked)
ollama pull gemma4:12b-it-q4_K_M && ollama serve   # model arms only
```

## Run

```sh
cargo run --release --locked -- fuzz --arm typed \
  --lean lean4/build/release/stage1/bin/lean \
  --nanoda nanoda/target/release/nanoda-probe \
  --llvm "$(dirname "$(xcrun --find llvm-cov)")" \
  --output runs/typed --requests 100
```

Run `cargo run -- --help` for the options. To compare arms, give them the same `--seed` and `--requests` and `--grow false`. The corpus then stays fixed, and every arm visits the same parents, sites and request seeds.

Before fuzzing, the run checks the Arena seeds and controls: each seed that has an edit site must be accepted by all three checkers, six Arena negatives must be refused by all, and a malformed export must be a parse error everywhere. Otherwise it stops.

Each request then picks the next corpus entry and one of its edit sites, asks the arm for a replacement and applies it. A new export is checked by all three checkers, and the official checker's coverage profile is converted into the kernel regions it reached. With `--grow true`, an export joins the corpus when all three checkers accept it and it reaches a kernel region that no corpus entry reached. Acceptance disagreements and unexplained outcomes are *leads*, and each is checked twice more.

## Output

`--output` must be a new directory. It receives:

- `run.json`: configuration, model digest, checker binaries, the kernel library and LLVM tools, and their hashes.
- `calibration.json`: verdicts and coverage for every seed and control.
- `attempts.jsonl`: one line per request, with its parent, site, seed, prompt, model reply, tokens, recipe, disposition (`failed`, `invalid`, `out_of_scope`, `unchanged`, `duplicate` or `checked`), mutant hash, verdicts and coverage.
- `regions.json`: the kernel's code regions (file, function, span), which coverage indexes.
- `inputs/` and `prompts/`: every checked export and every prompt, named by SHA-256.
- `leads.json` and `summary.json`: the leads with their repeat checks, and the totals. Coverage totals are the kernel's regions, those the seeds reach, the new regions beyond the seeds that runs the official kernel accepted reach (the primary measure), the further regions that only rejected runs reach, and the number of runs that left partial or no counts.

## Limits

- An edit replaces the value of a leading lambda body, paired with the declared type's forall, or of a `let`. The grammar is the original subterm, a bound variable, an application, and identity wrappers (`beta`, `let`) at the site's expected type, at most two operators deep. The walker does not infer arbitrary internal types.
- Coverage is LLVM region coverage of the official kernel's C++ sources and headers under `src/kernel/`: code regions, not branches, and not Nanoda or con-leche. It counts kernel code whichever Lean code calls it: declaration checking, but also the export parser and the replay's own checks. `leanchecker` runs with `--brief-errors`, which reports a rejection by the first line of its error, because pretty-printing the error would also reach kernel code. Corpus growth and the primary measure use accepted exports only.
- A checker that is stopped at its deadline leaves partial counts (continuous mode), which can claim a region it did not reach. Partial counts are recorded but neither admit an export nor count as new regions.
- Verdicts stay distinct: acceptance, typed rejection, parse error, unsupported input, Nanoda checking panic (how Nanoda refuses an ill-typed term), signal and timeout. A lead or a panic is not by itself a kernel bug, and agreement does not prove soundness.
- Arena labels apply to the original exports only. A mutant's verdict is unknown until it is observed.
- Each checker process has a 10-second deadline by default. Output size and descendant processes are not bounded.

## Development

```sh
cargo fmt --package libafl-llm -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Unit tests live in their modules and integration tests in `tests/`. The tests use stub checkers, stub LLVM tools and a stub Ollama server, so they need neither Lean, LLVM nor Ollama.

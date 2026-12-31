# libafl-llm

Here, we fuzz the official [Lean 4](https://lean-lang.org/) kernel with Gemma 4 using Rust on [LibAFL](https://github.com/AFLplusplus/LibAFL). We use the LLM to mutate the seed declarations, which come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena) and Lean's own tests, see the [bundled sources](seeds/README.md).

This is interesting because the kernel is the core of Lean and a bug in it can _verify_ a false theorem, so making sure that the kernel is actually correct is very important. Moreover, for the model, does local context make mutations more effective per unit of inference cost? This is the research question we are trying to answer. For this, we compare two approaches: a `minimal` prompt that stops at the subterm level, and a `typed` prompt that adds the expected type and the types of the binders in scope.

Furthermore, each request carries an _intent_ that sets the goal and the measure of success.

| Intent     | Edit                                            | Measured by                            |
| ---------- | ----------------------------------------------- | -------------------------------------- |
| `same`     | the same value by a route the kernel must check | accepted mutants                       |
| `near`     | a nearly equal value                            | distinct rejections                    |
| `boundary` | a value at a typing rule's boundary             | distinct rejections                    |

## How it works

1. **Load and check the seeds.** A persistent Lean worker elaborates each seed file and exports its declarations with their dependencies. Negative controls and a malformed export test the checkers first. A seed joins the corpus if the official kernel accepts it and it has at least one site; the other checkers may decline it.
2. **Choose a site.** A site is a subterm whose type Lean knows, or a universe level in a sort or constant, in the type or value of a declaration that the file defines. We keep only the sites that Lean prints and reads back unchanged. Requests take the seeds in turn, and each seed's corpus entries in turn, and draw one of the entry's declarations, then one of its sites, uniformly among the sites that the entry has not yet had with the request's intent, starting over once it has had them all. With the same `--seed`, each request goes to the same seed with the same intent in both arms.
3. **Ask and apply.** The model sees a Lean example (or `#check Sort (...)` at a universe-level site) with the edit goal in a comment, then returns one term or universe level. The worker elaborates term replies with everything in scope where the edited declaration starts, without giving Lean the expected type, and constructs universe-level replies without pre-simplifying `max` or `imax`, so near misses and boundary cases reach the kernel. Invalid, out-of-scope, unchanged and duplicate replies are recorded but not checked. The worker then replaces the subterm or universe level in place and copies only the path to it, so other uses of shared terms stay unchanged.
4. **Check and record.** The worker exports the edited declaration, the declarations that use it and their dependencies. The official kernel, and every other checker that did not reject the parent's same declarations, check identical bytes. The others are con-leche, its Rust sibling con-ron, sokonanoda (an independent checker that accepts every axiom), three builds of the official kernel (with a hardened allocator, with its assertions on and with sanitizers) and, if you have it, the kernel of the latest Lean release. The edited declaration keeps its place, so every later declaration that uses it is checked against it too. Each request goes in `attempts.jsonl`; the official kernel profile records which code regions it reached and how often. An accepted mutant joins the corpus if it reaches regions that its parent does not, no earlier mutant reached the same new regions from its parent, and the official kernel accepts its whole file. Disagreements, timeouts, signals, panics and unexplained outcomes become leads, which we check twice more.

### What the model sees

For example, this is the complete `minimal` prompt for the `same` intent at the site `motive N.zero` in the type of `nRec` from [070_nRec](seeds/tutorial/070_nRec.lean). The worker renames the binders around a site to `x1`, `x2` and so on.

```lean
-- You are testing the Lean 4 kernel's type checker.
-- Replace the right-hand side of the example with a different term that has the same value, so that the declaration is still accepted.
-- The kernel must show that your term is definitionally equal to the original, for example by beta reduction, unfolding a definition, a `let`, a recursor applied to a constructor, a projection of a structure value, eta expansion or proof irrelevance.
-- Your replacement scores when the kernel accepts it after checking work that the original did not need.
-- Write Lean terms such as `fun (x : A) => b`, `∀ (x : A), B`, `let x : A := v; b`, application `f a`, `@f a` to give implicit arguments, `Prop`, `Type`, `Sort 2`, constants with their universe levels such as `@Eq.refl.{1}` and projections such as `p.1`.
-- Give every `fun` and `∀` binder a type; a `let` can leave its type out, as in `let y := v; b`. `_` is only the name of a binder you do not use, never a term, so a `let` still needs a body. For example, `@Eq.refl.{1} A a` proves `@Eq.{1} A a a`.
-- Notation such as numerals, `+`, `∧` or `if` works where the environment declares what it stands for. Use only constants that the environment declares. Reply with only the replacement Lean term, without its type or Markdown, and keep it short.

universe u
-- x1 is in scope.
example :=
  x1 N.zero
```

The `typed` prompt replaces the two scope lines with the following Lean declarations and check.

```lean
universe u
variable {x1 : N → Sort u}

-- Expected type of the replacement
#check (Sort u)
```

### Measures

We compare two arms on the same visits and at the same inference cost, for each intent and split by whether a binder is in scope.

- **Distinct rejections above the floor**, the primary measure: the way a rejected mutant takes through the kernel is the set of code regions that its run reaches and its parent's run does not. Mutants that take the same way count once, and a way that a constant reply also takes does not count: `Prop`, `Type`, `fun (x : Prop) => x` and the nearest variable at a term site, or `0`, `1`, `2` and the last universe parameter at a universe-level site, need no model, and tried at every visited site (`floor.json`) they are rejected in more ways than the model's replies are. We do not count new regions from accepted mutants, because on Lean 4.38 none has reached a region that Lean's own library and the seeds do not.
- **Distinct rejections**: the same without the floor.
- **Accepted mutants**, for `same`. Wrapping the original in a `let` or a function counts too, and so does a constant that happens to fit, so read this one with care.
- **Replies that elaborate**: how much of the model's output gets as far as an edit.
- **Kernel work**: the sum of every region's execution count in a run. Unlike checker time, it is deterministic.

A region is a span of C++ under `src/kernel/` in the Lean code.

## Setup

Use Rust 1.93.1+, Python 3.12+ and Clang. Download the [Lean nightly](https://github.com/leanprover/lean4-nightly/releases/tag/nightly-2026-12-26) that `lean-toolchain` names, which includes the other checkers, and the latest release, [Lean 4.38.0-rc2](https://github.com/leanprover/lean4/releases/tag/v4.38.0-rc2), if you want to compare its kernel too. Then build the official kernel three times, with coverage, with its assertions on and with sanitizers, and sokonanoda, which takes about a minute.

```sh
export LIBAFL_LLM_LEAN=~/lean-4.39.0-nightly-2026-12-26-darwin_aarch64
export LIBAFL_LLM_RELEASE=~/lean-4.38.0-rc2-darwin_aarch64 # optional
python3 scripts/build_kernel.py
```

Install Ollama, start `ollama serve`, and run `ollama pull gemma4:12b-it-q4_K_M`.

To run on a rented GPU instead, see the [cloud guide](scripts/README.md).

## Run

Run from `libafl-llm/`, with the variables above set.

```sh
cargo run --release --locked -- fuzz --arm typed --output runs/typed
```

Run `cargo run -- fuzz --help` for all options. By default we use the tutorials in [seeds.json](seeds/seeds.json). Use `--group` to select a name prefix. An explicit `--seeds` selects the whole manifest unless you also pass `--group`.

Both `--seeds` and `--controls` take JSON manifests that pin each Lean file by SHA-256. To use your own sources, pass one or more files or directories to [manifest.py](scripts/manifest.py). It includes the immediate `.lean` files in each directory. Put the manifest beside or above the files and regenerate it after edits. Add `--revision` if you know the upstream revision.

```sh
python3 scripts/manifest.py my-seeds --output my-seeds/seeds.json
cargo run --release --locked -- check-sites --seeds my-seeds/seeds.json --output runs/check-custom
```

Only use sources you trust, since Lean runs commands such as `run_cmd` while elaborating them.

To check the Lean worker without Ollama, run `check-sites` with the same options except `--arm`. It reads every eligible site back and, by default, wraps one site per declaration and root in a `let` and checks the export (`--wrappers 0` skips this). The worker's own tests run with `lake test` in `worker/`, using the `lake` in the release.

The directory provided in `--output` receives the recorded run if everything succeeds and any preliminary results on error. In `scripts`, `analyze.py` summarises one run, `compare.py` compares two arms at the same inference cost, `calibrate.py` measures from the model server's log how many prompt tokens one output token costs, and `minimize.py` shrinks a lead export while keeping the checker verdicts you specify. It asks `check-exports`, which reads export paths from standard input and prints every checker's verdict on each as one JSON line.

## Limits

- **Where edits can go.** We edit the types and values of the definitions, theorems, opaque constants, axioms, inductive types and constructors that a file declares, including private ones and generated ones such as `casesOn`, but not names that Lean keeps for internal use, such as `_sunfold` or macro rules. After an edit to an inductive type, Lean infers the flags of its block again, such as `isK`. After any edit, the kernel regenerates the recursors of the edited and later inductive types, as the official checker does when it reads the export; if it rejects a block, the export keeps the old ones. Declarations that Lean derived from an edited block, such as `casesOn`, stay as they were, so they are checked against the edit. In each type and value we visit at most 2,048 nodes and sample at most 128 evenly spaced sites, skipping terms over 1,200 bytes (600 for an expected type, 400 for the type of a binder, 200 for a universe level).
- **What Lean accepts.** Replies are ordinary Lean terms, notation and `match` included. A term followed by its type, `e : T`, reads as `(e : T)`. They see the instances, notation, namespace and open declarations that Lean had at the start of the edited declaration's command, so an `open … in` or the namespace of a dotted name such as `def Foo.bar` does not apply. A reply is invalid if it leaves a `_` unsolved, uses `sorry`, adds an axiom (as `native_decide` does), fails to elaborate or runs out of heartbeats, and out of scope if it names an identifier, constant or universe that is not in scope.
- **What coverage means.** We measure only the official kernel, without two of its hash tables whose work depends on memory addresses. Coverage includes kernel code reached while reading exports; a rejected run stops at the rejected declaration. Timed-out runs have no complete profile and do not count.
- **Process limits.** Checkers have a 30-second deadline by default (`--timeout-ms`), and the Lean worker 60 seconds for each request (`--worker-timeout-ms`); slower hosts need more for the largest `perf/` seeds. Output size and child processes are not bounded.
- **How to read results.** Acceptance, rejection, setup or parse errors, unsupported input, panics, signals, timeouts and unknown outcomes are recorded separately. A lead does not prove a kernel bug, and agreement does not prove soundness. Some disagreements are known: the official kernel rejects a `let` around the parameters of an inductive type, which con-leche, con-ron and sokonanoda accept; con-leche and con-ron reject three seeds about universe levels; and sokonanoda rejects the Lean test `16491`. Arena's expected labels apply only to the original programs, not their mutants.

# libafl-llm

Here, we fuzz the official [Lean 4](https://lean-lang.org/) kernel with Gemma 4 using Rust on [LibAFL](https://github.com/AFLplusplus/LibAFL). We use the LLM to mutate the seed declarations, which come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena), see the [bundled sources](seeds/README.md).

This is interesting because the kernel is the core of Lean and a bug in it can _verify_ a false theorem, so making sure that the kernel is actually correct is very important. Moreover, for the model, does local context make mutations more effective per unit of inference cost? This is the research question we are trying to answer. For this, we compare two approaches: a `minimal` prompt that stops at the subterm level, and a `typed` prompt that adds the expected type and types of binders and constants.

Furthermore, each request carries an _intent_ that sets the goal and the measure of success.

| Intent     | Edit                                            | Measured by                            |
| ---------- | ----------------------------------------------- | -------------------------------------- |
| `same`     | the same value by a route the kernel must check | new regions from accepted runs         |
| `near`     | a nearly equal value                            | new checking regions                   |
| `boundary` | a value at a typing rule's boundary             | new checking regions and verdicts      |
| `cost`     | a value that costs more to check                | kernel work, checker time and timeouts |

## How it works

1. **Load and check the seeds.** A persistent Lean worker elaborates each seed file and exports its declarations with their dependencies. Negative controls and a malformed export test the checkers first. A seed joins the corpus if the official kernel accepts it and it has at least one site; the other checkers may decline it.
2. **Choose a site.** A site is a subterm whose type Lean knows, in the type or value of a declaration that the file defines. We keep only the sites that Lean prints and reads back unchanged. Requests take the corpus entries in turn and draw one of the entry's declarations, then one of its sites, uniformly. With a fixed corpus and the same `--seed`, both arms get the same visits.
3. **Ask and apply.** The model sees a Lean example with the edit goal in a comment, then returns one term. The worker elaborates it with everything in scope where the edited declaration starts, but without giving Lean the expected type, so near misses still reach the kernel. Invalid, out-of-scope, unchanged and duplicate replies are recorded but not checked. The worker then replaces the subterm in place and copies only the path to it, so other uses of shared terms stay unchanged.
4. **Check and record.** The official kernel, and every other checker that accepted the parent, check identical bytes. The others are con-leche, its Rust sibling con-ron, the official kernel with a hardened allocator and, if you have one, the kernel of a nightly. The edited declaration keeps its place, so every later declaration is checked against it too. Each request goes in `attempts.jsonl`; the official kernel profile records which code regions it reached and how often. Disagreements, timeouts, signals, panics and unexplained outcomes become leads, which we check twice more.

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

The `typed` prompt replaces the two scope lines with the following Lean declarations and checks.

```lean
section
  #check (@N.zero : N)
end

universe u
variable {x1 : N → Sort u}

-- Expected type of the replacement
#check (Sort u)
```

### Measures

- **New regions beyond the trivial floor**, the primary measure: kernel code regions that no seed reached and that a mutant accepted by the official kernel did, minus those that the trivial reply `let y := (orig :); @y` reaches at the sites the run visited. Any accepted edit that changes an inferred type takes the kernel down its general definitional-equality path once, and so does the trivial reply, so the floor keeps that path from deciding the measure. Each run checks the trivial reply once per visited site (`floor.json`); if some of them don't elaborate or finish checking, `floor_incomplete_sites` counts them and the measure becomes an upper bound.
- **New regions from accepted runs**: the same without the floor.
- **New checking regions**: new regions reached by any completed run, accepted or not, except code that only builds or catches a kernel exception. Near misses that the kernel checks deeply count here.
- **Kernel work**: the sum of every region's execution count in a run. Unlike checker time, it is deterministic.

A region is a span of C++ under `src/kernel/` in the Lean code.

## Setup

Use Rust 1.93.1+, Python 3.12+ and Clang. Download [Lean 4.38.0-rc2](https://github.com/leanprover/lean4/releases/tag/v4.38.0-rc2), which includes the other checkers, and a [nightly](https://github.com/leanprover/lean4-nightly/releases) if you want to compare its kernel too. Then build the official kernel with coverage, which takes a few seconds.

```sh
export LIBAFL_LLM_LEAN=~/lean-4.38.0-rc2-darwin_aarch64
export LIBAFL_LLM_NIGHTLY=~/lean-4.39.0-nightly-2026-12-23-darwin_aarch64 # optional
python3 scripts/build_kernel.py
```

Install Ollama, start `ollama serve`, and run `ollama pull gemma4:12b-it-q4_K_M`.

To run on a rented GPU instead, see [Cloud](#cloud).

## Run

Run from `libafl-llm/`, with the variables above set.

```sh
cargo run --release --locked -- fuzz --arm typed --output runs/typed
```

For information on more config, run `cargo run -- fuzz --help`. By default we use the tutorials in [seeds.json](seeds/seeds.json); `--group` and `--seeds` choose others. Only use sources you trust, since Lean runs commands such as `run_cmd` while elaborating them.

To check the Lean worker without Ollama, run `check-sites` with the same options except `--arm`. It reads every eligible site back and, by default, wraps one site per declaration and root in a `let` and checks the export (`--wrappers 0` skips this).

The directory provided in `--output` receives the recorded run if everything succeeds and any preliminary results on error. The analyse script is found in the `scripts` directory.

## Cloud

We rent one Vast.ai GPU, download Gemma once and reuse the instance for a series of builds and jobs. Run these commands from the repository root.

### Instance setup

Install uv, OpenSSH and rsync 3.1+ (on macOS, `brew install uv rsync`). Then give the Vast CLI your API key and the contents of your public key:

```sh
uv tool install vastai
vastai set api-key KEY
vastai create ssh-key "$(awk '{print $1, $2}' ~/.ssh/id_ed25519.pub)"
```

SSH uses `~/.ssh/id_ed25519`, or the key at `VAST_KEY`; add a key with a passphrase to your agent with `ssh-add` and keep its `.pub` file beside it. The [tools workflow](.github/workflows/tools.yml) publishes the image `ghcr.io/mkutay/libafl-llm-tools`, tagged with the hash of [`scripts/Dockerfile`](scripts/Dockerfile). Make the package public after its first push, or set `VAST_LOGIN`.

### Session

```sh
scripts/vast.py up
scripts/vast.py run typed-1 'target/release/libafl-llm fuzz --arm typed --lean "$LIBAFL_LLM_LEAN" \
  --nanoda "$LIBAFL_LLM_NANODA" --con-leche "$LIBAFL_LLM_CON_LECHE" --llvm "$LIBAFL_LLM_LLVM" \
  --output runs/typed-1'
scripts/vast.py sync       # after edits, copy the tree and rebuild
scripts/vast.py status
scripts/vast.py stop       # optional break
scripts/vast.py start      # reuse the disk, check and warm the model again
scripts/vast.py down       # permanently destroy the instance and disk
```

`up` rents the cheapest RTX 4090 with a 50 GB disk (`VAST_QUERY` and `VAST_DISK` change this). It builds the tree while it downloads and warms up the model, which can take an hour. If startup fails, it destroys the rental. If only the build fails, the instance keeps billing until you fix the code and run `sync` (which keeps the remote `runs/` and `target/`) or `down`.

Give each job a new name and write its outputs under `runs/NAME/`. `run` waits for the job and copies its outputs, log and records back; `--detach` returns at once, `--concurrent` lets jobs overlap and `wait NAME` resumes after a disconnect. `push`, `pull` and `ssh` reach the instance directly.

**Compare cloud results only with each other.** Run all arms and references on one instance, since regions, model replies and checker times depend on the platform.

### Costs and safeguards

Storage bills from creation, the GPU while it runs and downloads by the GB; the model alone is about 8 GB. `status` shows the credit spent since `up`. A watchdog stops the instance after three idle hours (`up --idle-hours H`, or 0 to disable it). A stopped instance still bills for storage and resumes only if its GPU is free. `stop` refuses while a job runs and `down` while a job's outputs are not copied back; **use `--force` only if you accept losing work.** Keep `runs/.vast/` until `down` confirms removal, and if it can't, check the [Vast console](https://cloud.vast.ai/instances/).

## Limits

- **Where edits can go.** We edit the types and values of the definitions, theorems, opaque constants, axioms, inductive types and constructors that a file declares, including private ones and generated ones such as `casesOn`, but not names that Lean keeps for internal use, such as `_sunfold` or macro rules. After an edit to an inductive type, Lean infers the flags of its block again, such as `isK`. After any edit, the kernel regenerates the recursors of the edited and later inductive types, as the official checker does when it reads the export; if it rejects a block, the export keeps the old ones. Declarations that Lean derived from an edited block, such as `casesOn`, stay as they were, so they are checked against the edit. In each type and value we visit at most 2,048 subterms and keep at most 128 sites, and we skip terms over 1,200 bytes (600 for an expected type, 400 for a binder or dependency type). The `typed` prompt lists at most 12 constants.
- **What Lean accepts.** Replies are ordinary Lean terms, notation and `match` included. They see the instances, notation, namespace and open declarations that Lean had at the start of the edited declaration's command, so an `open … in` or the namespace of a dotted name such as `def Foo.bar` does not apply. A reply is invalid if it leaves a `_` unsolved, uses `sorry`, adds an axiom (as `native_decide` does), fails to elaborate or runs out of heartbeats, and out of scope if it names an identifier, constant or universe that is not in scope.
- **What coverage means.** We measure only the official kernel, without two of its hash tables whose work depends on memory addresses. Coverage includes kernel code reached while reading exports; a rejected run stops at the rejected declaration. Timed-out runs have no complete profile and do not count.
- **Process limits.** Checkers have a 30-second deadline by default (`--timeout-ms`), and the Lean worker 60 seconds for each request (`--worker-timeout-ms`); slower hosts need more for the largest `perf/` seeds. Output size and child processes are not bounded.
- **How to read results.** Acceptance, rejection, setup or parse errors, unsupported input, panics, signals, timeouts and unknown outcomes are recorded separately. A lead does not prove a kernel bug, and agreement does not prove soundness. Some disagreements are known: the official kernel rejects a `let` around the parameters of an inductive type, which con-leche and con-ron unfold and accept, and those two reject three seeds about universe levels. Arena's expected labels apply only to the original programs, not their mutants.

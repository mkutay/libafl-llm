# libafl-llm

We fuzz the official [Lean 4](https://lean-lang.org/) kernel with Gemma 4 and [LibAFL](https://github.com/AFLplusplus/LibAFL) in Rust. The model edits a local subterm in a declaration from a [standalone Lean source file](seeds/README.md). The bundled programs come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena).

This is interesting because the kernel is the core of Lean and a bug in it can _verify_ a false theorem, so making sure that the kernel is actually correct is very important. Moreover, for the model, does local context make mutations more effective per unit of inference cost? This is the research question we are trying to answer. For this, we compare two approaches: a `minimal` prompt that stops at the subterm level, and a `typed` prompt that adds the expected type and types of binders and constants.

Furthermore, each request carries an _intent_ that sets the goal and the measure of success.

| Intent     | Edit                                            | Measured by                            |
| ---------- | ----------------------------------------------- | -------------------------------------- |
| `same`     | the same value by a route the kernel must check | new regions from accepted runs         |
| `near`     | a nearly equal value                            | new checking regions                   |
| `boundary` | a value at a typing rule's boundary             | new checking regions and verdicts      |
| `cost`     | a value that costs more to check                | kernel work, checker time and timeouts |

## How it works

1. **Load and check the sources.** A persistent Lean worker elaborates each file independently. It reuses imported environments across files with the same header. `LeanExport.Basic` exports local declarations with their transitive dependencies. Negative controls and a malformed export test the checkers. A seed joins the corpus only if the official kernel accepts the export and at least one site survives a Lean round trip. Comparison checkers can decline a seed.
2. **Choose a declaration and a site.** The worker walks the type and value of each declaration that the file defines, under the binders in scope. A subterm is a site if Lean knows or can infer its type, and it is eligible if Lean prints it and reads it back unchanged. Imported declarations are never edited, including after corpus growth. Both arms draw a declaration uniformly from those with at least one eligible site, then a site uniformly from that declaration.
3. **Ask and apply.** The model sees a Lean example with the edit goal in a comment, then returns one term. The worker elaborates it at the site, without the site's expected type, in the environment where the edited declaration starts: the file's imports, the declarations before it, the instances, notation and other extension state that Lean had at the start of the command that declared it, the namespace and open declarations there, its universe parameters and the binders around the site. Any Lean term can work, including notation and `match`. A tactic block needs a type ascription, because the reply has no expected type. A reply that names anything outside that scope is out of scope. Invalid, out-of-scope, unchanged and duplicate replies are recorded but not checked. The worker replaces the subterm in place and copies the nodes on the path to it, so other uses of shared terms stay unchanged. Auxiliary declarations that elaboration creates, such as a matcher, go before the edited declaration, or before its inductive block, which they may not use. The edited declaration keeps its place, so the checkers also check every later declaration against the edit.
4. **Check and record.** The official kernel and every comparison checker that accepted the parent check identical bytes. Each request goes in `attempts.jsonl`; the official kernel profile records which code regions it reached and how often. Disagreements, timeouts, signals, parse panics and unexplained outcomes become leads, which we check twice more.

### What the model sees

For example, this is the complete `minimal` prompt for the `same` intent at the site `motive N.zero` in the type of `nRec` from [070_nRec](seeds/tutorial/070_nRec.lean). The worker names the binders around a site `x1`, `x2` and so on.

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

- **New regions beyond the trivial floor**, the primary measure: kernel code regions that no seed reached and that a mutant accepted by the official kernel did, except those that the trivial reply `let y := (orig); @y` reaches at a site the run visited. After its requests, a run checks that reply once per visited site and records it in `floor.json`. A wrapper that does not elaborate or whose official check does not finish leaves the floor incomplete at its site; the summary counts such sites as `floor_incomplete_sites`, and unless that is 0 the measure is an upper bound. Any accepted change of a declaration's inferred type takes the kernel's general definitional-equality path once, and the wrapper takes it too, so the floor keeps that path from deciding the measure.
- **New regions from accepted runs**: the same without the floor, reported alongside. It rewards edits that stay valid but take the kernel down another path.
- **New checking regions**: new regions reached by any completed run, accepted or not, excluding code that only builds or catches a kernel exception. It also rewards near misses that the kernel checks deeply before rejecting.
- **Kernel work**: the sum of every kernel region's execution count in a run. Unlike checker time, which is also recorded, it is deterministic.

A region is a span of C++ under `src/kernel/` in the Lean code.

## Setup

Use Rust 1.93.1+ and Clang. From the directory containing `libafl-llm/`, build the [Lean 4.36.0 kernel](https://github.com/mkutay/lean4/blob/ecf6e526fbab154bce752432c3d71a80f757bacf/doc/make/index.md) with coverage and install Nanoda 0.4.33.

```sh
git clone --branch kernel-coverage https://github.com/mkutay/lean4 &&
  git -C lean4 checkout --detach ecf6e526fbab154bce752432c3d71a80f757bacf &&
  cmake -S lean4 --preset release -DKERNEL_COVERAGE=ON \
    -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ &&
  cmake --build lean4/build/release --parallel 8

cargo install --locked --git https://github.com/ammkrn/nanoda_lib \
  --rev 7aa17cf6d5aca6a298db935f5a317076db2d1e25 \
  --root nanoda --bin nanoda_bin nanoda_lib
```

Use `bin/con-leche` from the Lean 4.36.0 release. If you use Elan, install the release with `elan toolchain install v4.36.0` and find the binary with `ELAN_TOOLCHAIN=v4.36.0 elan which con-leche`.

Install Ollama, start `ollama serve`, and run `ollama pull gemma4:12b-it-q4_K_M`.

To run on a rented GPU instead, see [Cloud](#cloud).

## Run

Run from `libafl-llm/` with your con-leche path and the LLVM tools that match the Clang used to build Lean.

```sh
llvm_bin=$(llvm-config --bindir) # for linux
llvm_bin=$(dirname "$(xcrun --find llvm-cov)") # for mac
cargo run --release --locked -- fuzz --arm typed \
  --lean ../lean4/build/release/stage1/bin/lean \
  --nanoda ../nanoda/bin/nanoda_bin \
  --con-leche ../lean-4.36.0-darwin_aarch64/bin/con-leche \
  --llvm "$llvm_bin" \
  --output runs/typed
```

Use `check-sites` to verify the Lean worker without Ollama. It calibrates the same seeds as `fuzz` and checks that every eligible site reads back unchanged. By default it wraps one site per declaration and root (type or value) in a `let` and sends the export to the official kernel and the comparison checkers that accepted the seed. Use `--wrappers 0` for round trips only. See `sites.jsonl` for individual results and `check.json` for totals.

```sh
cargo run --release --locked -- check-sites --wrappers 1 \
  --lean ../lean4/build/release/stage1/bin/lean \
  --nanoda ../nanoda/bin/nanoda_bin \
  --con-leche ../lean-4.36.0-darwin_aarch64/bin/con-leche \
  --llvm "$llvm_bin" \
  --output runs/sites
```

By default, `--group tutorial/` selects the tutorials in [seeds.json](seeds/seeds.json).
Use `--group perf/` for the performance group or `--group ''` for all candidates.
`--seeds PATH` selects a single `.lean` file, the immediate `.lean` files in a directory,
or a JSON manifest with a revision and SHA-256 hashes. Custom paths default to all
names. `--controls PATH` accepts the same inputs and defaults to [controls.json](seeds/controls.json).
Use only trusted sources. Lean executes commands such as `run_cmd` during elaboration.

The worker exchanges JSON lines over stdin and stdout and writes large exports
in a private temporary directory. In `calibration.json`, `source_sha256` identifies
the source and `sha256` identifies the bytes seen by the checkers. A row whose input
stopped calibration also records the `error`. The run stores
admitted and checked exports in `inputs/`. For more options, use `cargo run -- fuzz --help`.

The directory provided in `--output` receives the recorded run if everything succeeds and any preliminary results on error. The analyse script is found in the `scripts` directory.

## Cloud

Rent one Vast.ai GPU, download Gemma once, and reuse the instance for a series of builds and jobs. Run the commands below from the repository root.

### Instance setup

Install uv, OpenSSH, and rsync 3.1 or newer (on macOS, `brew install uv rsync`). The script uses uv to run the pinned Vast Python SDK. Install the Vast CLI for account setup, save your API key, and register the contents of your public key.

```sh
uv tool install vastai
vastai set api-key KEY
vastai create ssh-key "$(awk '{print $1, $2}' ~/.ssh/id_ed25519.pub)"
```

You can also set `VAST_API_KEY`. SSH uses `~/.ssh/id_ed25519` unless you set `VAST_KEY` to another private key path. For a passphrase-protected key, keep the matching `.pub` file beside it and run `ssh-add ~/.ssh/id_ed25519` or, on macOS, `ssh-add --apple-use-keychain ~/.ssh/id_ed25519`.

The [tools workflow](.github/workflows/tools.yml) publishes `ghcr.io/mkutay/libafl-llm-tools` with the first 16 hex digits of [`scripts/Dockerfile`](scripts/Dockerfile)'s SHA-256 as its tag. Make the GitHub package public after the first push. `up` checks the tag before renting. Use `VAST_IMAGE` to override the image or `VAST_LOGIN` for a private registry.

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

`up` chooses the cheapest matching RTX 4090 with a 50 GB disk. Override the offer filter with `VAST_QUERY` and the disk size with `VAST_DISK`. The first startup can take an hour. The release build runs alongside the model download, digest check, and warm-up. If startup fails before preparation succeeds, `up` destroys the rental. If only the build fails, the instance keeps billing while you fix the code and run `sync` or `down`.

`sync` sends tracked and unignored files, preserving remote `runs/` and `target/`. Use `push PATH...` or `pull PATH...` for individual repository paths. Use `ssh` for a login shell in `/opt/libafl-llm` or `ssh COMMAND` to run a command there.

Give each job a fresh name and write its outputs under `runs/NAME/`. Jobs run detached on the host. By default `run` waits, copies the outputs, log, script, PID, exit status, source changes and host record, then returns the job's exit status. Use `--detach` to return immediately and `--concurrent` to allow overlap. After a disconnect or failed copy, run `scripts/vast.py wait NAME` to resume.

`status` shows a job as `finished` once it writes an exit status. Until then, the job is `running` while its PID still belongs to the job script and `lost` otherwise. For a lost job, `wait NAME` copies whatever remains, warns that the outputs are partial, and exits with code 1. For both finished and lost jobs, a clean rsync dry run creates `runs/NAME.copied` and `status` shows `copied`.

**Compare cloud results only with each other.** Run all arms and references on one instance. Coverage regions, model replies and checker deadlines depend on the platform and hardware.

### Costs and safeguards

Storage bills from creation, GPU time from `running`, and downloads inside the container by the GB. The model alone is about 8 GB. `status` reports the change in account credit since `up`, including bandwidth and any other account activity.

The watchdog checks every five minutes and stops the instance after three idle hours. Set `up --idle-hours H` to change this or use zero to disable it. Running jobs, interactive SSH, recent commands, preparation and job completion count as activity. Check `status` for the latest watchdog decision. Without Vast's container credentials, idle stop is disabled.

A stopped instance still bills for storage. It can resume only if the same GPU is free. `stop` refuses while a job is running. `down` also refuses if any finished or lost job lacks a verified copy or if it cannot check jobs over SSH. Copy results before stopping. If the instance is already stopped, use `start` to check it again. **Use `--force` only if you accept losing work.**

Keep the local `runs/.vast/` directory until `down` confirms removal. If creation returns no ID or removal cannot be confirmed, check the [Vast console](https://cloud.vast.ai/instances/) for a billable rental.

## Limits

- **Where edits can go.** We edit the types and values of the safe, non-internal definitions, theorems, opaque constants, axioms, inductive types and constructors that the file declares, private ones included, and generated ones such as `casesOn` and `brecOn`. The export holds these declarations with their dependencies, so the checkers check every one after an edit against it. Declarations with internal names, which Lean generates for its own use, such as `_sunfold` and macro rules, appear only where one of them uses them. The kernel checks an inductive block as a unit, so a site in an inductive type sees only the declarations before its block, and a site in a constructor also sees the block's inductive types. After such an edit, the worker lets the kernel regenerate the block's recursors, as the official checker does when it reads the export. If the kernel rejects the edited block, the export keeps the old recursors, so a comparison checker that accepts the block still fails on them unless they match. A recursor that the edited block no longer generates also stays, because later declarations may use it. The declarations that Lean derives from a block, such as `casesOn`, stay as elaborated, so the checkers check them against the edit. A site's type comes from its context, such as the declaration's type, a `let`'s type or a function's domain, or else from Lean's type inference. In each type and value, we visit at most 2,048 subterms and keep at most 128 eligible sites. The limits are 1,200 bytes per term, 600 per expected type and 400 per binder or dependency type. The `typed` prompt lists at most 12 constants.
- **What Lean accepts.** Replies elaborate as ordinary Lean terms. Unsolved `_` holes, `sorry`, an axiom that elaboration adds (as `native_decide` does), elaboration errors, running out of Lean's default heartbeats and recursion deeper than 1,024 levels make a reply invalid. Unknown identifiers, constants and universes are out of scope. Replies see the extension state, such as instances, notation and structures, that Lean had when it began the command that declared the edited declaration. So a declaration that a command generates, such as a structure's projection, does not see what the same command registers, and scoped instances and notation count only where their namespace was open at that point. Names resolve in the namespace and open declarations of that point too, so neither `open … in` nor the namespace that a dotted name such as `def Foo.bar` opens for its own body applies. Prompts print full names, which read back either way.
- **What coverage means.** We measure only the official kernel. Coverage includes kernel code reached while reading exports; a rejected run stops at the rejected declaration. Timed-out runs have no complete profile and do not count.
- **Process limits.** Checkers have a 30-second deadline by default (`--timeout-ms`), so that it stops only runaway checks, even on slower hosts. The Lean worker has a 60-second deadline for each request, such as loading a file or finding its sites (`--worker-timeout-ms`); slower hosts need more for the largest `perf/` seeds. Output size and child processes are not bounded.
- **How to read results.** Acceptance, rejection, setup or parse errors, unsupported input, panics, signals, timeouts and unknown outcomes are recorded separately. A lead does not prove a kernel bug, and agreement does not prove soundness. Lean 4.36.0 has a known universe-normalisation gap around `imax 1 (u+1)`; con-leche also treats theorem bodies as opaque. In an inductive block, the official kernel rejects a `let` around a constructor's return type, around an occurrence of the block's types or their parameters, or around the whole type of an inductive type with parameters; con-leche reduces such a `let` and accepts, and Nanoda accepts or panics. con-leche also rejects the official recursor rules when a recursive field's type contains a `let`, even in a file that Lean accepts. Arena’s verdicts describe the original inputs. Mutants have no expected verdict.

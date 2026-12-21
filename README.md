# libafl-llm

Here, we fuzz the official [Lean 4](https://lean-lang.org/) kernel with Gemma 4 using Rust on [LibAFL](https://github.com/AFLplusplus/LibAFL). We use the LLM to mutate the seed declarations, which come from [Lean Kernel Arena](https://github.com/leanprover/lean-kernel-arena), see the [bundled exports](arena/README.md).

This is interesting because the kernel is the core of Lean and a bug in it can _verify_ a false theorem, so making sure that the kernel is actually correct is very important. Moreover, for the model, does local context make mutations more effective per unit of inference cost? This is the research question we are trying to answer. For this, we compare two approaches: a `minimal` prompt that stops at the subterm level, and a `typed` prompt that adds the expected type and types of binders and constants.

Furthermore, each request carries an _intent_ that sets the goal and the measure of success.

| Intent     | Edit                                            | Measured by                            |
| ---------- | ----------------------------------------------- | -------------------------------------- |
| `same`     | the same value by a route the kernel must check | new regions from accepted runs         |
| `near`     | a nearly equal value                            | new checking regions                   |
| `boundary` | a value at a typing rule's boundary             | new checking regions and verdicts      |
| `cost`     | a value that costs more to check                | kernel work, checker time and timeouts |

## How it works

1. **Check the setup and seeds.** Negative controls and a malformed export test the checkers. A seed joins the corpus only if the official kernel accepts it and Lean can print and read back at least one edit site without changing it. Nanoda and con-leche need not accept it; con-leche, for example, does not support axioms other than Lean's standard ones.
2. **Choose a declaration and a site.** A site is a subterm with a known type in the value of one of the entry's last 16 value declarations (`def`, `thm` or `opaque`): its declaration's name, its path from the value, and the binders and expected type in scope. For each declaration, we replay only the declarations before it, then print each site in Lean and read it back. A request draws a declaration uniformly from those with at least one site that reads back unchanged, then one of those sites uniformly. Both prompt styles draw from the same sites.
3. **Ask and apply.** The model sees a Lean example with the edit goal in a comment, then returns one term. We elaborate it in the original scope, including local definitions, without giving Lean an expected type hint. Lean's `Init` library is loaded, so numerals, operators and `if` elaborate as in ordinary Lean. The result must use only variables, constants and universes in scope: the constants declared before the edited declaration, its universe parameters and the binders around the site. A reply whose notation needs an `Init` constant that the export lacks, such as `ite` for `if`, is out of scope. Invalid, out-of-scope, unchanged and duplicate replies are recorded but not checked. We copy the branch leading to the chosen site so other uses of shared terms stay unchanged. The edited declaration keeps its place among the declarations, so the checkers also check every later declaration against its new value. Rows keep their ids: the new rows and the edited declaration follow every existing row, and the later declarations follow them.
4. **Check and record.** The official kernel and every comparison checker that accepted the parent check identical bytes. Each request goes in `attempts.jsonl`; the official kernel profile records which code regions it reached and how often. Disagreements, timeouts, signals, parse panics and unexplained outcomes become leads, which we check twice more.

### What the model sees

For example, this is the complete `minimal` prompt for the `same` intent at a site in `PSigma.snd`.

```lean
-- You are testing the Lean 4 kernel's type checker.
-- Replace the right-hand side of the example with a different term that has the same value, so that the declaration is still accepted.
-- The kernel must show that your term is definitionally equal to the original, for example by beta reduction, unfolding a definition, a `let`, a recursor applied to a constructor, a projection of a structure value, eta expansion or proof irrelevance.
-- Your replacement scores when the kernel accepts it after checking work that the original did not need. A term with a different value is rejected and scores nothing.
-- There is no notation. Write core Lean: `fun (x : A) => b`, `∀ (x : A), B`, `let x : A := v; b`, application `f a`, `@f a` to give implicit arguments, `Prop`, `Type`, `Sort 2`, constants with their universe levels such as `@Eq.refl.{1}` and projections such as `p.1`.
-- Give every `fun` and `∀` binder a type; a `let` can leave its type out, as in `let y := v; b`. `_` is only the name of a binder you do not use, never a term, so a `let` still needs a body. There are no operators such as `+` or `∧`; for example, `@Eq.refl.{1} A a` proves `@Eq.{1} A a a`.
-- Use only constants that the environment declares. Reply with only the replacement Lean term, without its type or Markdown, and keep it short.

universe u v
-- x1 and x2 are in scope.
example :=
  @PSigma.{u, v} x1 x2
```

The `typed` prompt replaces the two scope lines with the following Lean declarations and checks.

```lean
section
  universe u v
  #check (@PSigma.{u, v} : {α : Sort u} → (β : α → Sort v) → Sort (max (max 1 u) v))
end

universe u v
variable (x1 : Sort u) (x2 : x1 → Sort v)

-- Expected type of the replacement
#check (Sort (max (max 1 u) v))
```

### Measures

- **New regions beyond the trivial floor**, the primary measure: kernel code regions that no seed reached and that a mutant accepted by the official kernel did, except those that the trivial reply `let y := (orig); @y` reaches at a site the run visited. After its requests, a run checks that reply once per visited site and records it in `floor.json`. Any accepted change of a declaration's inferred type takes the kernel's general definitional-equality path once, and the wrapper takes it too, so the floor keeps that path from deciding the measure.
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

To run on a rented GPU instead, see [`cloud/README.md`](cloud/README.md).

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

For information on more config, run `cargo run fuzz --help`.

The directory provided in `--output` receives the recorded run if everything succeeds and any preliminary results on error. The analyse script is found in the `scripts` directory.

## Limits

- **Where edits can go.** We edit only the values of `def`, `thm` and `opaque` declarations, and only the last 16 of them in each export. We inspect at most 128 sites per declaration. Types come from annotations, visible function domains and limited inference. Definitions are not unfolded, so some subterms have no site. We skip terms that are too large or that Lean cannot print and read back unchanged. The limits are 1,200 bytes per term, 600 per expected type and 400 per binder or dependency type.
- **What Lean accepts.** The helper supports core terms such as applications, lambdas, dependent functions, lets, projections, sorts and literals, and `Init`'s operators, `if`, anonymous constructors, `show` and type ascriptions. A numeric projection such as `x.1` on a structure is the projection function if the export declares it before the edited declaration, and otherwise the primitive projection. It does not support commands, tactics, `do`, `match` or `let rec`. Elaboration may insert instances or coercions that the reply does not name; if the export does not declare one before the edited declaration, the reply is out of scope. If the export redefines an `Init` constant with another type, the helper works without `Init` from that constant on. Unsolved `_` holes are invalid. Prompts do not list every available constant, and binder names are omitted.
- **What coverage means.** We measure only the official kernel. Coverage includes kernel code reached while reading exports; a rejected run stops at the rejected declaration. Timed-out runs have no complete profile and do not count.
- **Process limits.** Checkers have a 10-second deadline by default (`--timeout-ms`). Lean's helper has a 60-second deadline. Output size and child processes are not bounded.
- **How to read results.** Acceptance, rejection, setup or parse errors, unsupported input, panics, signals, timeouts and unknown outcomes are recorded separately. A lead does not prove a kernel bug, and agreement does not prove soundness. Lean 4.36.0 has a known universe-normalisation gap around `imax 1 (u+1)`; con-leche also treats theorem bodies as opaque. Arena's expected labels apply only to the original exports, not their mutants.

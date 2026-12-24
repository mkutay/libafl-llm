-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! The motive's universe parameter is called `u_1` if `u` is taken. -/
-- inductive LNameU.{u} (α : Sort u) : Type where
--   | mk
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [`u] 1 [{
  name := `LNameU
  type := .forallE `α (.sort (.param `u)) (.sort 1) .default
  ctors := [
    { name := `LNameU.mk
      type := .forallE `α (.sort (.param `u)) (.app (.const `LNameU [.param `u]) (.bvar 0)) .implicit }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

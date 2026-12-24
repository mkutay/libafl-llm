-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! The motive's universe parameter is called `u` if that name is free. -/
-- inductive LNameV.{v} (α : Sort v) : Type where
--   | mk
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [`v] 1 [{
  name := `LNameV
  type := .forallE `α (.sort (.param `v)) (.sort 1) .default
  ctors := [
    { name := `LNameV.mk
      type := .forallE `α (.sort (.param `v)) (.app (.const `LNameV [.param `v]) (.bvar 0)) .implicit }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

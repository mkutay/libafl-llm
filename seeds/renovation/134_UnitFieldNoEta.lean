-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A structure with a field of type `Unit`, but without eta. -/
-- inductive UnitFieldNoEta : Type where
--   | mk (u : Unit)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `UnitFieldNoEta
  type := .sort 1
  ctors := [
    { name := `UnitFieldNoEta.mk
      type := .forallE `u (.const `Unit []) (.const `UnitFieldNoEta []) .default }]
  isImpredicative := false, isK := false, hasProjections := true
  hasEta := false, hasLargeElim := true }] false

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A unit-like type with projections, but without eta. -/
-- inductive NEUnit : Type where
--   | mk
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `NEUnit
  type := .sort 1
  ctors := [
    { name := `NEUnit.mk
      type := .const `NEUnit [] }]
  isImpredicative := false, isK := false, hasProjections := true
  hasEta := false, hasLargeElim := true }] false

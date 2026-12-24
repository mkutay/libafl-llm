-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A unit-like type without projections (and hence without eta). -/
-- inductive NPUnit : Type where
--   | mk
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `NPUnit
  type := .sort 1
  ctors := [
    { name := `NPUnit.mk
      type := .const `NPUnit [] }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

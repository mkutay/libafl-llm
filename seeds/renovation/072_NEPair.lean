-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A structure with projections, but without eta. -/
-- inductive NEPair : Type where
--   | mk (a : Nat) (b : Bool)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `NEPair
  type := .sort 1
  ctors := [
    { name := `NEPair.mk
      type := .forallE `a (.const `Nat []) (.forallE `b (.const `Bool []) (.const `NEPair []) .default) .default }]
  isImpredicative := false, isK := false, hasProjections := true
  hasEta := false, hasLargeElim := true }] false

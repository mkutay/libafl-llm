-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A structure without projections. -/
-- inductive PNoProj : Type where
--   | mk (a : Nat) (b : Bool)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `PNoProj
  type := .sort 1
  ctors := [
    { name := `PNoProj.mk
      type := .forallE `a (.const `Nat []) (.forallE `b (.const `Bool []) (.const `PNoProj []) .default) .default }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

inductive NList (α : Type) : Type where
  | nil
  | cons (a : α) (t : NList α)

/-! A nested inductive type without large elimination; its auxiliary type does not have it either. -/
-- inductive NTreeSmall : Type where
--   | node (cs : NList NTreeSmall)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `NTreeSmall
  type := .sort 1
  ctors := [
    { name := `NTreeSmall.node
      type := .forallE `cs (.app (.const `NList []) (.const `NTreeSmall [])) (.const `NTreeSmall []) .default }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := false }] false

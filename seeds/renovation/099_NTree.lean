-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

inductive NList (α : Type) : Type where
  | nil
  | cons (a : α) (t : NList α)

/-! A nested inductive type. -/
-- inductive NTree : Type where
--   | node (cs : NList NTree)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `NTree
  type := .sort 1
  ctors := [
    { name := `NTree.node
      type := .forallE `cs (.app (.const `NList []) (.const `NTree [])) (.const `NTree []) .default }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

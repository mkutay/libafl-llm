-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A proposition need not be impredicative if all its fields are proofs. -/
-- inductive PredAnd (a b : Prop) : Prop where
--   | intro (ha : a) (hb : b)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 2 [{
  name := `PredAnd
  type := .forallE `a (.sort 0) (.forallE `b (.sort 0) (.sort 0) .default) .default
  ctors := [
    { name := `PredAnd.intro
      type := .forallE `a (.sort 0) (.forallE `b (.sort 0) (.forallE `ha (.bvar 1) (.forallE `hb (.bvar 1) (.app (.app (.const `PredAnd []) (.bvar 3)) (.bvar 2)) .default) .default) .implicit) .implicit }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := false }] false

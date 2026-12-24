-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A mutual block in `Type` can have large elimination. -/
-- mutual
-- inductive LMutA : Type where
--   | a (b : LMutB)
--   | nil
-- inductive LMutB : Type where
--   | b (a : LMutA)
-- end
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `LMutA
  type := .sort 1
  ctors := [
    { name := `LMutA.a
      type := .forallE `b (.const `LMutB []) (.const `LMutA []) .default },
    { name := `LMutA.nil
      type := .const `LMutA [] }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }, {
  name := `LMutB
  type := .sort 1
  ctors := [
    { name := `LMutB.b
      type := .forallE `a (.const `LMutA []) (.const `LMutB []) .default }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A proposition with one constructor without fields can have large elimination with `hasEta`. -/
-- inductive LTrueEta : Prop where
--   | intro
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `LTrueEta
  type := .sort 0
  ctors := [
    { name := `LTrueEta.intro
      type := .const `LTrueEta [] }]
  isImpredicative := false, isK := false, hasProjections := true
  hasEta := true, hasLargeElim := true }] false

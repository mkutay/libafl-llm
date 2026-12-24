-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A proposition with one constructor without fields can have large elimination with `isK`. -/
-- inductive LTrueK : Prop where
--   | intro
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `LTrueK
  type := .sort 0
  ctors := [
    { name := `LTrueK.intro
      type := .const `LTrueK [] }]
  isImpredicative := false, isK := true, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

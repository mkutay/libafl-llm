-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! `isK` without large elimination. -/
-- inductive KTrue : Prop where
--   | intro
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `KTrue
  type := .sort 0
  ctors := [
    { name := `KTrue.intro
      type := .const `KTrue [] }]
  isImpredicative := false, isK := true, hasProjections := false
  hasEta := false, hasLargeElim := false }] false

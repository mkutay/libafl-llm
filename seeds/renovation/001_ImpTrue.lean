-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! An impredicative proposition. -/
-- inductive ImpTrue : Prop where
--   | intro
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `ImpTrue
  type := .sort 0
  ctors := [
    { name := `ImpTrue.intro
      type := .const `ImpTrue [] }]
  isImpredicative := true, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := false }] false

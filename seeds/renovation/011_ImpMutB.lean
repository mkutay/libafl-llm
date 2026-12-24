-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! The types of a mutual block can all be impredicative. -/
-- mutual
-- inductive ImpMutA : Prop where
--   | a
-- inductive ImpMutB : Prop where
--   | b
-- end
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `ImpMutA
  type := .sort 0
  ctors := [
    { name := `ImpMutA.a
      type := .const `ImpMutA [] }]
  isImpredicative := true, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := false }, {
  name := `ImpMutB
  type := .sort 0
  ctors := [
    { name := `ImpMutB.b
      type := .const `ImpMutB [] }]
  isImpredicative := true, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := false }] false

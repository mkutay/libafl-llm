-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-!
A type in `Type` may do without large elimination: its recursor then has a motive into `Prop` only,
and no reduction rules.
-/
-- inductive SBool : Type where
--   | t
--   | f
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `SBool
  type := .sort 1
  ctors := [
    { name := `SBool.t
      type := .const `SBool [] },
    { name := `SBool.f
      type := .const `SBool [] }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := false }] false

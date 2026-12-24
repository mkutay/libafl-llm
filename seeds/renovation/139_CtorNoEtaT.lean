-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A structure like `CtorEtaT`, but without eta. -/
-- inductive CtorNoEtaT : Type where
--   | mk (val : Bool) (proof : True)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 0 [{
  name := `CtorNoEtaT
  type := .sort 1
  ctors := [
    { name := `CtorNoEtaT.mk
      type := .forallE `val (.const `Bool []) (.forallE `proof (.const `True []) (.const `CtorNoEtaT []) .default) .default }]
  isImpredicative := false, isK := false, hasProjections := true
  hasEta := false, hasLargeElim := true }] false

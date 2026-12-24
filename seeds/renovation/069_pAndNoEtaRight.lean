-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! A proposition with projections, but without eta and large elimination. -/
-- inductive PAndNoEta (a b : Prop) : Prop where
--   | intro (ha : a) (hb : b)
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [] 2 [{
  name := `PAndNoEta
  type := .forallE `a (.sort 0) (.forallE `b (.sort 0) (.sort 0) .default) .default
  ctors := [
    { name := `PAndNoEta.intro
      type := .forallE `a (.sort 0) (.forallE `b (.sort 0) (.forallE `ha (.bvar 1) (.forallE `hb (.bvar 1) (.app (.app (.const `PAndNoEta []) (.bvar 3)) (.bvar 2)) .default) .default) .implicit) .implicit }]
  isImpredicative := false, isK := false, hasProjections := true
  hasEta := false, hasLargeElim := false }] false

/-- Projecting out of a proposition with projections, but without eta. -/
def pAndNoEtaRight : ∀ (a b : Prop), PAndNoEta a b → b := fun a b h => h.2

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! Like `Eq`, but without `isK`, and hence without large elimination. -/
-- inductive SEq.{u} {α : Sort u} (a : α) : α → Prop where
--   | refl : SEq a a
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [`u] 2 [{
  name := `SEq
  type := .forallE `α (.sort (.param `u)) (.forallE `a (.bvar 0) (.forallE `a (.bvar 1) (.sort 0) .default) .default) .implicit
  ctors := [
    { name := `SEq.refl
      type := .forallE `α (.sort (.param `u)) (.forallE `a (.bvar 0) (.app (.app (.app (.const `SEq [.param `u]) (.bvar 1)) (.bvar 0)) (.bvar 0)) .implicit) .implicit }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := false }] false

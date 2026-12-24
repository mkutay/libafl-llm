-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! The motive's universe parameter is called `u_2` if `u` and `u_1` are taken. -/
-- inductive LNameU1.{u, u_1} (α : Sort u) (β : Sort u_1) : Type where
--   | mk
-- Declared directly, because the `inductive` command would choose other flags.
run_cmd liftCoreM <| addDecl <| .inductDecl [`u, `u_1] 2 [{
  name := `LNameU1
  type := .forallE `α (.sort (.param `u)) (.forallE `β (.sort (.param `u_1)) (.sort 1) .default) .default
  ctors := [
    { name := `LNameU1.mk
      type := .forallE `α (.sort (.param `u)) (.forallE `β (.sort (.param `u_1)) (.app (.app (.const `LNameU1 [.param `u, .param `u_1]) (.bvar 1)) (.bvar 0)) .implicit) .implicit }]
  isImpredicative := false, isK := false, hasProjections := false
  hasEta := false, hasLargeElim := true }] false

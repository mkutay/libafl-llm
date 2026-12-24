-- Adapted from Lean Kernel Arena’s shared-type.lean to keep the metaprogram’s helpers local.
import Lean
open Lean Elab Command

/-!
A small declaration that mentions a type of 2⁶⁰ leaves with 60 distinct subterms.
-/

-- inductive SharedNested : Type
--   | mk : (x : Nat) → (conj% 60 (x = x) → List SharedNested) → SharedNested
-- Declared through the kernel only: the `inductive` command does not finish on this type.
run_cmd liftCoreM do
  -- `P ∧ P` for the innermost `P := (x = x)`, then `Q ∧ Q` for the result `Q`, and so on, 60 times.
  let conjEq := (60 : Nat).fold (fun _ _ Q => mkApp2 (mkConst ``And) Q Q)
    (mkApp3 (mkConst ``Eq [1]) (mkConst ``Nat) (.bvar 0) (.bvar 0))
  addDecl <| .inductDecl [] 0 [{
    name := `SharedNested, type := mkSort 1
    ctors := [{
      name := `SharedNested.mk
      type := .forallE `x (mkConst ``Nat) (.forallE `f
        (.forallE `h conjEq (mkApp (mkConst ``List [0]) (mkConst `SharedNested)) .default)
        (mkConst `SharedNested) .default) .default }]
    isImpredicative := false, isK := false, hasProjections := false, hasEta := false
    hasLargeElim := true }] false

-- Adapted from Lean Kernel Arena’s shared-type.lean to keep the elaborator’s helper local.
import Lean
open Lean Elab Term

/-!
A small declaration that mentions a type of 2⁶⁰ leaves with 60 distinct subterms.
-/

/-- `conj% n P` is `P ∧ P`, then `Q ∧ Q` for the result `Q`, and so on, `n` times. It
elaborates `P` once and shares it. -/
elab "conj% " n:num P:term:max : term => do
  let P ← elabTermEnsuringType P (mkSort .zero)
  return n.getNat.fold (fun _ _ Q => mkApp2 (mkConst ``And) Q Q) P

theorem sharedLet : conj% 60 (0 = 0) → conj% 60 (0 = 0) :=
  let x := 0
  let _y := 0
  fun (h : conj% 60 (x = x)) => h

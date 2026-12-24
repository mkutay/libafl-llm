-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Tactic

structure UnitField where
  u : Unit

structure Mixed (A B : Type) where
  b : B
  u : Unit
  t : True
  e : A = B

/--
Unit-like eta for a structure whose fields are proofs, `Unit`, and (after instantiating the
parameters) a function into a unit-like structure.
-/
theorem unitLikeNested : ∀ (p q : Mixed Nat (Bool → UnitField)), p = q :=
  fun p q => by
    -- Only the kernel compares the sides: Lean’s elaborator does not equate them.
    run_tac do
      let some (_, _, rhs) := (← getMainTarget).eq? | throwError "expected an equality"
      (← getMainGoal).assign (← Meta.mkEqRefl rhs)

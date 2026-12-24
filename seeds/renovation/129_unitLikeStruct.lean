-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Tactic

structure UnitField where
  u : Unit

/-- Unit-like eta for a structure whose only field is of type `Unit`. -/
theorem unitLikeStruct : ∀ (p q : UnitField), p = q :=
  fun p q => by
    -- Only the kernel compares the sides: Lean’s elaborator does not equate them.
    run_tac do
      let some (_, _, rhs) := (← getMainTarget).eq? | throwError "expected an equality"
      (← getMainGoal).assign (← Meta.mkEqRefl rhs)

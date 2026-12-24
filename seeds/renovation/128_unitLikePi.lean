-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Tactic

/-- Unit-like eta for a function type: any two `p q : α → Unit` are equal. -/
theorem unitLikePi : ∀ (α : Type) (p q : α → Unit), p = q :=
  fun α p q => by
    -- Only the kernel compares the sides: Lean’s elaborator does not equate them.
    run_tac do
      let some (_, _, rhs) := (← getMainTarget).eq? | throwError "expected an equality"
      (← getMainGoal).assign (← Meta.mkEqRefl rhs)

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Tactic

structure ProofField : Type where
  p : True

/-- Unit-like eta for a structure in `Type` whose only field is a proof of `True`. -/
theorem unitLikeProofField : ∀ (p q : ProofField), p = q :=
  fun p q => by
    -- Only the kernel compares the sides: Lean’s elaborator does not equate them.
    run_tac do
      let some (_, _, rhs) := (← getMainTarget).eq? | throwError "expected an equality"
      (← getMainGoal).assign (← Meta.mkEqRefl rhs)

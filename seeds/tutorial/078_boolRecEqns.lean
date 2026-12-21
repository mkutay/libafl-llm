-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Reduction behavior of `Bool.rec` -/
theorem boolRecEqns.{u} :
  (∀ {motive : Bool → Sort u} (falseVal : motive false) (trueVal : motive true),
    Bool.rec falseVal trueVal false = falseVal) ∧
  (∀ {motive : Bool → Sort u} (falseVal : motive false) (trueVal : motive true),
    Bool.rec falseVal trueVal true = trueVal) := by
  constructor <;> intros <;> rfl

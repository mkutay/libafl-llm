-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Definitional equality between lambdas -/
def defEqLambda : ∀ (f : (Prop → Prop) → Prop) (g : (a : Prop → Prop) → f a), f (fun p => p → p) :=
  fun f g => g (fun p => p → p)

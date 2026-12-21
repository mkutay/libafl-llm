-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Dependent type (forall) -/
def dependentType : Prop := ∀ (p: Prop), p

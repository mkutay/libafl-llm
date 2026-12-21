-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Type inference of local variables -/
def inferVar : ∀ (f : Prop) (g : f), f := fun f g => g

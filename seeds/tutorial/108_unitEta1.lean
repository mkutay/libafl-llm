-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Unit eta -/
def unitEta1 : ∀ (x y : Unit), x = y := fun _ _ => rfl

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Unit eta -/
def unitEta3 : ∀ (x y : PUnit.{0}), x = y := fun _ _ => rfl

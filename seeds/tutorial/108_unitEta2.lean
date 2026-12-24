-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Unit eta -/
def unitEta2.{u} : ∀ (x y : PUnit.{u}), x = y := fun _ _ => rfl

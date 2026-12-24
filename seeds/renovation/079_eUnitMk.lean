-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive EUnit : Type where
  | mk

/-- Every value of a unit-like type with `hasEta` is definitionally equal to its constructor. -/
def eUnitMk : ∀ (x : EUnit), Eq x EUnit.mk := fun x => Eq.refl x

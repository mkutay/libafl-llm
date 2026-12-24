-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive EUnit : Type where
  | mk

/-- Any two values of a unit-like type with `hasEta` are definitionally equal. -/
def eUnitEq : ∀ (x y : EUnit), Eq x y := fun x y => Eq.refl x

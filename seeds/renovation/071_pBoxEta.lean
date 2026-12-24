-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive PBox (α : Type) : Type where
  | mk (x : α)

/-- Structure eta for a type with `hasEta` and parameters. -/
def pBoxEta : ∀ (α : Type) (x : PBox α), Eq x (PBox.mk x.1) :=
  fun α x => Eq.refl x

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive PPair : Type where
  | mk (a : Nat) (b : Bool)

/-- Structure eta for a type with `hasEta`. -/
def pPairEta : ∀ (x : PPair), Eq x (PPair.mk x.1 x.2) :=
  fun x => Eq.refl x

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive PPair : Type where
  | mk (a : Nat) (b : Bool)

/-- Projecting out of a type with `hasProjections`. -/
def pPairFst : PPair → Nat := fun p => p.1

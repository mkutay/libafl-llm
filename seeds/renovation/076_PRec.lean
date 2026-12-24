-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A recursive type can have projections. -/
inductive PRec : Type where
  | mk (n : Nat) (f : Nat → PRec)

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A structure with projections. -/
inductive PPair : Type where
  | mk (a : Nat) (b : Bool)

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A unit-like type with eta. -/
inductive EUnit : Type where
  | mk

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A structure with parameters and projections. -/
inductive PBox (α : Type) : Type where
  | mk (x : α)

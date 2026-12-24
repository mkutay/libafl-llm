-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive NBox (α : Type) : Type where
  | mk (x : α)

/-- A nested inductive type with one constructor can have projections. -/
inductive NBProj : Type where
  | mk (n : Nat) (b : NBox NBProj)

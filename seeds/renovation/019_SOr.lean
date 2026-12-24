-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A proposition with two constructors without large elimination. -/
inductive SOr (a b : Prop) : Prop where
  | inl (h : a)
  | inr (h : b)

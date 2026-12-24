-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A type in `Sort (max 1 u)` is never a proposition, so it can have large elimination. -/
inductive LPolyMax.{u} : Sort (max 1 u) where
  | a
  | b

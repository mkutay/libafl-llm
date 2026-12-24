-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A type in `Sort (u + 1)` is never a proposition, so it can have large elimination. -/
inductive LPolySucc.{u} : Sort (u + 1) where
  | a
  | b

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A type in `Sort u` with one constructor without fields can have large elimination with `hasEta`. -/
inductive LPolyUnit.{u} : Sort u where
  | a

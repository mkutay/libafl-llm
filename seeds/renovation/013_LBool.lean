-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A type in `Type` with large elimination: its recursor has a motive into `Sort u`. -/
inductive LBool : Type where
  | t
  | f

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A proposition with one constructor whose fields are proofs can have large elimination with `hasEta`. -/
inductive LAnd (a b : Prop) : Prop where
  | intro (ha : a) (hb : b)

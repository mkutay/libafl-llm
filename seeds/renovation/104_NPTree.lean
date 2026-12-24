-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive NPBox (p : Prop) : Prop where
  | mk (h : p)

/-- A proposition nested through a proposition with projections. -/
inductive NPTree : Prop where
  | node (b : NPBox NPTree)
  | leaf

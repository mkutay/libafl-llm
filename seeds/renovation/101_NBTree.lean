-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive NBox (α : Type) : Type where
  | mk (x : α)

/-- Nested through a structure; the auxiliary type for `NBox NBTree` gets projections, but no eta. -/
inductive NBTree : Type where
  | leaf
  | node (b : NBox NBTree)

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `max (max (imax (u + 1) u) 1) (u + 1) ≤ max (imax (u + 1) u) 1`: both sides are `u + 1`. -/
inductive levelBasPairLe.{u} : Sort (max (imax (u + 1) u) 1 + 1) where
  | mk (x : Sort (max (max (imax (u + 1) u) 1) (u + 1)))

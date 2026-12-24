-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `imax u v ≤ max u v`: if `v` is `0`, the left side is `0`; otherwise they are equal. -/
inductive levelImaxLeMax.{u, v} : Sort (max u v + 1) where
  | mk (x : Sort (imax u v))

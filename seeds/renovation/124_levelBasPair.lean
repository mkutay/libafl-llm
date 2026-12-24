-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `max (imax (u + 1) u) 1 = max (max (imax (u + 1) u) 1) (u + 1)`: both sides are `u + 1`, as seen by a case split on `u = 0`. -/
def levelBasPair.{u} : Sort ((max (imax (u + 1) u) 1) + 1) := Sort (max (max (imax (u + 1) u) 1) (u + 1))

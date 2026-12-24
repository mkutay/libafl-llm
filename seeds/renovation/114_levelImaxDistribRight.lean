-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `imax u (max v w) = max (imax u v) (imax u w)`: `imax` distributes over `max` on the right. -/
def levelImaxDistribRight.{u, v, w} : Sort ((imax u (max v w)) + 1) := Sort (max (imax u v) (imax u w))

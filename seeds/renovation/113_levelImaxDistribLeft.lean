-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `imax (max u v) w = max (imax u w) (imax v w)`: `imax` distributes over `max` on the left. -/
def levelImaxDistribLeft.{u, v, w} : Sort ((imax (max u v) w) + 1) := Sort (max (imax u w) (imax v w))

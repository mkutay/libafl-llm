-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `imax u (imax u v) = imax u v`: if `v` is `0`, both are `0`; otherwise both are `max u v`. -/
def levelImaxTwice.{u, v} : Sort ((imax u (imax u v)) + 1) := Sort (imax u v)

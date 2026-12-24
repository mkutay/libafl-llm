-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `imax u (imax v w) = imax (max u v) w`: if `w` is `0`, both are `0`; otherwise both are `max u v w`. -/
def levelImaxNested.{u, v, w} : Sort ((imax u (imax v w)) + 1) := Sort (imax (max u v) w)

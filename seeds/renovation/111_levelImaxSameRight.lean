-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `imax (imax u w) w = imax u w`: if `w` is `0`, both are `0`; otherwise both are `max u w`. -/
def levelImaxSameRight.{u, w} : Sort ((imax (imax u w) w) + 1) := Sort (imax u w)

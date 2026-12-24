-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `max (imax (u + 1) u) 1 = u + 1`: for `u = 0`, both are `1`; otherwise `imax (u + 1) u` is `u + 1`. -/
def levelImaxSuccSelfMaxOne.{u} : Sort ((max (imax (u + 1) u) 1) + 1) := Sort (u + 1)

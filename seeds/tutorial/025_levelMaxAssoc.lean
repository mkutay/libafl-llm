-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Level equality: `max` is associative (`max (max u v) w ≈ max u (max v w)`).
-/
def levelMaxAssoc.{u, v, w} :
    Sort (max u (max v w) + 1) := Sort (max (max u v) w)

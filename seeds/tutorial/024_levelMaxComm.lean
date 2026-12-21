-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Level equality: `max` is commutative (`max u v ≈ max v u`).
-/
def levelMaxComm.{u, v} : Sort (max v u + 1) := Sort (max u v)

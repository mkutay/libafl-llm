-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/--
A structure like `PSigma`, in `Sort (max u v)`, with projections, eta and large elimination: it is a
proposition for `u` and `v` zero.
-/
inductive PSigmaLike.{u, v} (α : Sort u) (β : α → Sort v) : Sort (max u v) where
  | mk (fst : α) (snd : β fst)

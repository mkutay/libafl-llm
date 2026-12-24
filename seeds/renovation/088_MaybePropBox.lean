-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/--
A type in `Sort u` whose only field is a proof whenever the type is a proposition, with large
elimination: it has one constructor and eta.
-/
inductive MaybePropBox.{u} (α : Sort u) : Sort u where
  | mk (x : α)

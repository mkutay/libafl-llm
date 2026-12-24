-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- An impredicative proposition with a field in an arbitrary universe `Sort u`. -/
inductive ImpAnySort.{u} (α : Sort u) : Prop where
  | intro (x : α)

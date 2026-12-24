-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- An impredicative proposition may have fields in any universe, here in `Type`. -/
inductive ImpExists (α : Type) (p : α → Prop) : Prop where
  | intro (w : α) (h : p w)

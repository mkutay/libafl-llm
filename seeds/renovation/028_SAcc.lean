-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `Acc` itself, impredicative and without large elimination. -/
inductive SAcc.{u} {α : Sort u} (r : α → α → Prop) : α → Prop where
  | intro (x : α) (h : ∀ y, r y x → SAcc r y) : SAcc r x

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- Like `Eq`, with `isK` and large elimination. -/
inductive KEq.{u} {α : Sort u} (a : α) : α → Prop where
  | refl : KEq a a

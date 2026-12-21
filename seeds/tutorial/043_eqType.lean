-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Equality, as an important indexed non-recursive data type -/
def eqType.{u_1} : {α : Sort u_1} → α → α → Prop := @Eq

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Reducing Nat literals -/
theorem natLitEq : nat_lit 3 = Nat.succ (Nat.succ (Nat.succ Nat.zero)) := Eq.refl (nat_lit 3)

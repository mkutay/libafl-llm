-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive KEq.{u} {α : Sort u} (a : α) : α → Prop where
  | refl : KEq a a

/-- K-like reduction: the recursor of `KEq` reduces even if the major premise is a variable. -/
def kEqK : ∀ (h : KEq 0 0), Eq (@KEq.rec Nat 0 (fun _ _ => Nat) 5 0 h) 5 :=
  fun h => Eq.refl 5

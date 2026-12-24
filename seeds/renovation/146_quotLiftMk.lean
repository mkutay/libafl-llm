-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- The computation rule of quotients, for a quotient of a proposition. -/
theorem quotLiftMk : ∀ (P : Prop) (r : P → P → Prop) (α : Sort 1) (f : P → α)
    (h : ∀ x y, r x y → f x = f y) (z : P), Quot.lift f h (Quot.mk r z) = f z :=
  fun P r α f h z => rfl

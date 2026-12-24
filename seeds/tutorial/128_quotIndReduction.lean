-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Reduction behavior of `Quot.ind` on `Quot.mk`. -/
theorem quotIndReduction.{u} :
  ∀ {α : Sort u} (r : α → α → Prop) {β : Quot r → Prop}
    (mk : ∀ a : α, β (Quot.mk r a)) (a : α),
      Quot.ind (r := r) (β := β) mk (Quot.mk r a) = mk a := by
  intro α r β mk a
  rfl

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Reduction behavior of `Quot.lift` on `Quot.mk`. -/
theorem quotLiftReduction.{u,v} :
  ∀ {α : Sort u} {r : α → α → Prop} {β : Sort v}
    (f : α → β) (h : ∀ (a b : α), r a b → f a = f b) (a : α),
      Quot.lift f h (Quot.mk r a) = f a := by
  intro α r β f h a
  rfl

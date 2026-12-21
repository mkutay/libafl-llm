-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Asserting the type of `Quot.ind`. -/
def quotIndType.{u} :
  ∀ {α : Sort u} {r : α → α → Prop} {β : Quot r → Prop}
    (mk : ∀ a : α, β (Quot.mk r a)) (q : Quot r),
      β q :=
  @Quot.ind

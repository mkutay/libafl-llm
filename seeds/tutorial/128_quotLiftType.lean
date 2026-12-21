-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Asserting the type of `Quot.lift`. -/
def quotLiftType.{u,v} :
  ∀ {α : Sort u} {r : α → α → Prop} {β : Sort v}
    (f : α → β) (h : ∀ (a b : α), r a b → f a = f b),
      Quot r → β :=
  @Quot.lift

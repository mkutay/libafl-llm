-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Asserting the type of `Quot.sound`. -/
def quotSoundType.{u} :
  ∀ {α : Sort u} {r : α → α → Prop} {a b : α},
    r a b → Quot.mk r a = Quot.mk r b :=
  @Quot.sound

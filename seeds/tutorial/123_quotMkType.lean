-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Asserting the type of `Quot.mk`. -/
def quotMkType.{u} :
  ∀ {α : Sort u} (r : α → α → Prop) (a : α), Quot r :=
  @Quot.mk

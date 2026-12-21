-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
def constType : Type → Type → Type := fun x _ => x

/-! Lambda reduction -/
def betaReduction : constType Prop (Prop → Prop) := ∀ p : Prop, p

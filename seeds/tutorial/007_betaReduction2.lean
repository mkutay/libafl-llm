-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
def constType : Type → Type → Type := fun x _ => x

/-! Lambda reduction under binder -/
def betaReduction2 : ∀ (p : Prop), constType Prop (Prop → Prop) := fun p => p

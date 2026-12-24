-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- Structure eta on the major premise of `And.rec`. -/
theorem andMajorEta : ∀ (P Q : Prop) (A : Type) (f : P → Q → A) (x : P ∧ Q),
    @Eq A (And.rec f ⟨x.1, x.2⟩) (And.rec f x) :=
  fun P Q A f x => Eq.refl (And.rec (motive := fun _ => A) f x)

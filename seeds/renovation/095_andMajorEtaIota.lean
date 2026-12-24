-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/--
Structure eta on the major premise of `And.rec`, reducing it: `And.rec f x` is `f x.1 x.2`. Unlike
`andMajorEta`, this does not follow from proof irrelevance.
-/
theorem andMajorEtaIota : ∀ (P Q : Prop) (A : Type) (f : P → Q → A) (x : P ∧ Q),
    @Eq A (And.rec f x) (f x.1 x.2) :=
  fun P Q A f x => Eq.refl (f x.1 x.2)

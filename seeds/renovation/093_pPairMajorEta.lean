-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive PPair : Type where
  | mk (a : Nat) (b : Bool)

/-- Structure eta on the major premise of the recursor of a structure in `Type` with `hasEta`. -/
theorem pPairMajorEta : ∀ (A : Type) (f : Nat → Bool → A) (x : PPair),
    @Eq A (PPair.rec f (PPair.mk x.1 x.2)) (PPair.rec f x) :=
  fun A f x => Eq.refl (PPair.rec (motive := fun _ => A) f x)

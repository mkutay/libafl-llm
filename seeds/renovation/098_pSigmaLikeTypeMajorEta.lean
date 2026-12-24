-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive PSigmaLike.{u, v} (α : Sort u) (β : α → Sort v) : Sort (max u v) where
  | mk (fst : α) (snd : β fst)

/-- Structure eta on the major premise of the recursor of `PSigmaLike.{1, 1}`, which is a type. -/
theorem pSigmaLikeTypeMajorEta : ∀ (P : Type) (Q : P → Type) (A : Type) (f : ∀ p, Q p → A)
    (x : PSigmaLike.{1, 1} P Q),
    @Eq A (PSigmaLike.rec f x) (f x.1 x.2) :=
  fun P Q A f x => Eq.refl (f x.1 x.2)

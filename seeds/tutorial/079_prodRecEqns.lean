-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Reduction behavior of `Prod.rec` -/
theorem prodRecEqns.{u} :
  ∀ {α β : Type} {motive : α × β → Sort u} (f : (a : α) → (b : β) → motive (a, b)) (a : α) (b : β),
    Prod.rec f (a, b) = f a b := by
  intros; rfl

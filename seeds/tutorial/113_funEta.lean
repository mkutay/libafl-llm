-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Function eta for non-dependent functions. -/
theorem funEta :
  ∀ (α : Type) (β : Type) (f : α → β), (fun x => f x) = f :=
  fun _ _ f => rfl

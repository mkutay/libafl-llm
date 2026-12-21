-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Function eta for dependent functions (pi types). -/
theorem funEtaDep :
  ∀ (α : Type) (β : α → Type) (f : ∀ a, β a), (fun a => f a) = f :=
  fun _ _ f => rfl

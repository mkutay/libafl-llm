-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Structure eta -/
def structEta.{u} : ∀ (α β : Type u) (x : α × β), x = ⟨x.1, x.2⟩ ∧ ⟨x.1, x.2⟩ = x:= fun _ _ _ => ⟨rfl, rfl⟩

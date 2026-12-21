-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
theorem pImpliesP (p : Prop) (h : p) : p := h

/-! A theorem can refer to another theorem -/
theorem thmProof : ∀(p : Prop), (p → p) → (p → p) := fun p => pImpliesP (p → p)

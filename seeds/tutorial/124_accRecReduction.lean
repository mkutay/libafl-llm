-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! `Acc.rec` reduces on `Acc.intro`. -/
theorem accRecReduction :
  ∀ {α : Type} (r : α → α → Prop) (a : α)
    (h : ∀ b, r b a → Acc r b) (p : Bool),
    Acc.rec (motive := fun _ _ => Bool) (fun _ _ _ => p) (Acc.intro (x := a) h) = p := by
  intro α r a h p
  rfl

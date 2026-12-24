-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive MaybePropBox.{u} (α : Sort u) : Sort u where
  | mk (x : α)

/-- Eliminating `MaybePropBox` into its parameter. -/
noncomputable def maybePropBoxGet.{u} : ∀ (α : Sort u), MaybePropBox α → α :=
  fun α t => MaybePropBox.rec (motive := fun _ => α) (fun x => x) t

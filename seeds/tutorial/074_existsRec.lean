-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Inductive predicates eliminate into Prop if they have one constructors and it carries data. -/
def existsRec.{u} : ∀ {α : Sort u} {p : α → Prop} {motive : Exists p → Prop} (intro : ∀ (w : α) (h : p w), motive ⟨w,h⟩)
  (t : Exists p), motive t := @Exists.rec

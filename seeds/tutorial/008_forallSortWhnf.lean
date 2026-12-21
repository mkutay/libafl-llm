-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! The binding domain of a forall may need to be reduce before it is a sort -/
def forallSortWhnf : Prop := ∀ (p : id Prop) (x : p),  p

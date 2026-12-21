-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Proof irrelevance: every `Prop` is a subsingleton, if `p : Prop` then all elements of `p`
are definitionally equal.
-/
def proofIrrelevance : ∀ (p : Prop) (h1 h2 : p), h1 = h2 := fun _ _ _ => rfl

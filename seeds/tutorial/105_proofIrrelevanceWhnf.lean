-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Proof irrelevance: if `p : A` and `A` is definitionally equal to `Prop`, then all elements of `p`
are still definitionally equal. Just applying proof irrelevance at `Sort 0` isn't sufficient.
-/
def proofIrrelevanceWhnf : ∀ (p : id Prop) (h1 h2 : p), h1 = h2 := fun _ _ _ => rfl

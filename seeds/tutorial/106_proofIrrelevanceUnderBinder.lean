-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Proof irrelevance applies to any two terms of a proposition, not just to variables.
Checking this definition needs `F (h b) ≡ F (h a)`, i.e. `h b ≡ h a`. Both are proofs of
`P`, since `h : A → P`, so they are definitionally equal even though their arguments are
not. A checker that compares the two applications structurally, without first noticing
that they are proofs, wrongly rejects this.
-/
def proofIrrelevanceUnderBinder :
    ∀ (A : Type) (a b : A) (P : Prop) (F : P → Prop) (h : A → P), F (h b) → F (h a) :=
  fun _ _ _ _ _ _ x => x

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive SortElimProp (b : Bool) : Bool → Bool → Prop where
  | mk (b1 b2 : Bool) : SortElimProp b b2 b1

/--
Inductive predicates with one constructor that carries data eliminate into Prop only, even if the data
is known from the type, e.g. a parameter or an index. (Before the kernel renovation, [Lean PR #16595](https://github.com/leanprover/lean4/pull/16595), they
eliminated into Sort.)
-/
def sortElimPropRec : ∀ {b : Bool} {motive : ∀ b1 b2, SortElimProp b b1 b2 → Prop}
  (mk : ∀ b1 b2, motive b2 b1 (.mk b1 b2)) (b1 b2 : Bool) (x : SortElimProp b b1 b2), motive b1 b2 x := @SortElimProp.rec

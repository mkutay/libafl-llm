-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive SortElimProp (b : Bool) : Bool → Bool → Prop where
  | mk (b1 b2 : Bool) : SortElimProp b b2 b1

/--
Inductive predicates eliminate into Sort if they have one constructors and it carries data, but the data is
known from the type, e.g. a parameter or an index
-/
noncomputable def sortElimPropRec.{u} : ∀ {b : Bool} {motive : ∀ b1 b2, SortElimProp b b1 b2 → Sort u}
  (mk : ∀ b1 b2, motive b2 b1 (.mk b1 b2)) (b1 b2 : Bool) (x : SortElimProp b b1 b2), motive b1 b2 x := @SortElimProp.rec

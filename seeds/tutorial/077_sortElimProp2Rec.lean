-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive SortElimProp2 (b : Bool) : Bool → Bool → Prop where
  | mk (b1 b2 : Bool) : SortElimProp2 b b2 (id b1)

/--
Inductive predicates eliminate into Sort if they have one constructors and it carries data, but the data is
known from the type, e.g. a parameter or an index. However, it must occur directly in the result type,
with no intervening reduction.
-/
def sortElimProp2Rec : ∀ {b : Bool} {motive : ∀ b1 b2, SortElimProp2 b b1 b2 → Prop}
  (mk : ∀ b1 b2, motive b2 b1 (.mk b1 b2)) (b1 b2 : Bool) (x : SortElimProp2 b b1 b2), motive b1 b2 x := @SortElimProp2.rec

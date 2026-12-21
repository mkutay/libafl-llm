-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive PredWithTypeField : Prop where
  | mk (α : Type) : PredWithTypeField

/--
An inductive proposition can have constructors with fields of arbitrary level.
-/
def predWithTypeField : Prop := PredWithTypeField

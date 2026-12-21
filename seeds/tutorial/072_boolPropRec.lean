-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive BoolProp : Prop where
  | a : BoolProp
  | b : BoolProp

/-! Inductive predicates eliminate into Prop if they have more than one constructor. -/
def boolPropRec : ∀ {motive : BoolProp → Prop} (a : motive BoolProp.a) (b : motive BoolProp.b) (x : BoolProp), motive x := @BoolProp.rec

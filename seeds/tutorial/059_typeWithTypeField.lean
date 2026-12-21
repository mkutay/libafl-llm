-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive TypeWithTypeField : Type 1 where
  | mk (α : Type) : TypeWithTypeField

/--
An inductive type can have fields of level up to that of the inductive.
-/
def typeWithTypeField : Type 1 := TypeWithTypeField

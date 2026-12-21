-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive TypeWithTypeFieldPoly : Type (u + 1) where
  | mk (α : Type u) : TypeWithTypeFieldPoly

/--
An inductive type can have fields of level up to that of the inductive (polymorphic variant).
-/
def typeWithTypeFieldPoly.{u} : Type (u + 1) := TypeWithTypeFieldPoly

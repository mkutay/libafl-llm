-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive RTree : Type where
  | leaf
  | node (children : Bool → RTree) : RTree

/-- Asserting the type of the generated recursor. -/
noncomputable def rTreeRec := @RTree.rec

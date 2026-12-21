-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive RTree : Type where
  | leaf
  | node (children : Bool → RTree) : RTree

noncomputable def RTree.left (t : RTree) : RTree :=
  RTree.rec (motive := fun _ => RTree) .leaf (fun children _ => children true) t

/-! Reduction behavior of `RTree.rec` on `RTree.mk`. -/
theorem rtreeRecReduction : ∀ (t1 t2 : RTree),
  (RTree.node (Bool.rec t2 t1)).left = t1 := fun _ _ => rfl

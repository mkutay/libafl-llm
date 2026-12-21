-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive N : Type where
  | zero : N
  | succ : N → N

inductive Color where
  | r
  | b

inductive RBTree (α : Type u) : Color → N → Type u where
  | leaf : RBTree α .b .zero
  | red {n} : RBTree α .b n → α → RBTree α .b n → RBTree α .r n
  | black {c1 c2 n} : RBTree α c1 n → α → RBTree α c2 n → RBTree α .b n.succ

noncomputable def RBTree.id {α : Type} {c : Color} {n : N} (t : RBTree α c n) : RBTree α c n :=
  RBTree.rec .leaf
    (fun _ a _ ih1 ih2 => RBTree.red ih1 a ih2)
    (fun _ a _ ih1 ih2 => RBTree.black ih1 a ih2)
    t

/-! Reduction behavior of `RBTree.rec` -/
theorem RBTree.id_spec : ∀ {α : Type} {c : Color} {n : N} (t : RBTree α c n), t.id = t := by
  intro α c n t
  induction t
  · rfl
  · dsimp [RBTree.id]
    congr
  · dsimp [RBTree.id]
    congr

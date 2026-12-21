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

/-! A recursive indexed data type -/
def rbTreeDef.{u} : Type u → Color → N → Type u := RBTree

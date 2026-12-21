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

/-! Asserting the type of the generated recursor -/
noncomputable def rbTreeRef.{u} : ∀ {α : Type u}
  {motive : (a : Color) → (a_1 : N) → RBTree α a a_1 → Sort u},
   motive Color.b N.zero RBTree.leaf →
      ({n : N} →
          (a : RBTree α Color.b n) →
            (a_1 : α) →
              (a_2 : RBTree α Color.b n) →
                motive Color.b n a → motive Color.b n a_2 → motive Color.r n (a.red a_1 a_2)) →
        ({c1 c2 : Color} →
            {n : N} →
              (a : RBTree α c1 n) →
                (a_1 : α) →
                  (a_2 : RBTree α c2 n) → motive c1 n a → motive c2 n a_2 → motive Color.b n.succ (a.black a_1 a_2)) →
          {a : Color} → {a_1 : N} → (t : RBTree α a a_1) → motive a a_1 t := @RBTree.rec

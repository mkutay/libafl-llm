-- Adapted from Lean Kernel Arena’s nat-lit-open.lean as ordinary theorems.
/-!
Nat literals next to a variable.

The kernel computes a `Nat` operation natively only if both arguments are
literals. In these statements one argument contains a variable, so a checker
has to use the defining equations of the operation, on a literal that is too
large to be counted down.
-/

theorem natLitOffsetBeq (x : Nat) :
    Nat.beq (Nat.add x (nat_lit 5000)) (nat_lit 3) = false :=
  Eq.refl (Nat.beq (Nat.add x (nat_lit 5000)) (nat_lit 3))

theorem natLitOffsetPred (x : Nat) :
    Nat.pred (Nat.add x (nat_lit 5000)) = Nat.add x (nat_lit 4999) :=
  Eq.refl (Nat.pred (Nat.add x (nat_lit 5000)))

-- Adapted from Lean Kernel Arena’s nat-lit-open.lean as ordinary theorems.
/-!
Nat literals next to a variable.

The kernel computes a `Nat` operation natively only if both arguments are
literals. In these statements one argument contains a variable, so a checker
has to use the defining equations of the operation, on a literal that is too
large to be counted down.
-/

theorem natLitOpenMul (x : Nat) :
    Nat.mul x (nat_lit 18446744073709551616) =
      Nat.add (Nat.mul x (nat_lit 18446744073709551615)) x :=
  Eq.refl (Nat.mul x (nat_lit 18446744073709551616))

theorem natLitOpenSub (x : Nat) :
    Nat.sub x (nat_lit 18446744073709551616) =
      Nat.pred (Nat.sub x (nat_lit 18446744073709551615)) :=
  Eq.refl (Nat.sub x (nat_lit 18446744073709551616))

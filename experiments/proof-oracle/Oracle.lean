prelude
import Init.Prelude

def unequalClaim : Prop := Eq Nat.zero (Nat.succ Nat.zero)

theorem oracleProof : Eq Nat.zero Nat.zero :=
  Eq.refl Nat.zero

#print axioms oracleProof
#print axioms unequalClaim

prelude
import Init.Prelude

/-! Small closed declarations for differential and metamorphic kernel checks.
Negative cases change exported core terms after this valid file is elaborated. -/

namespace KernelPilot

def unequalClaim : Prop := Eq Nat.zero (Nat.succ Nat.zero)

theorem reflZero : Eq Nat.zero Nat.zero := Eq.refl Nat.zero

def naturalIdentity (n : Nat) : Nat := n

def universeIdentity.{u} (A : Sort u) (x : A) : A := x

def dependentLet (n : Nat) : Nat :=
  let m : Nat := n
  let h : Eq m n := Eq.refl n
  (fun (_ : Eq m n) => m) h

theorem dependentProof (n : Nat) : (let m : Nat := n; Eq m n) :=
  Eq.refl n

structure Cell where
  value : Nat

def projection (cell : Cell) : Nat := cell.value

noncomputable def matchNatural (n : Nat) : Nat :=
  Nat.rec Nat.zero (fun _ result => Nat.succ result) n

end KernelPilot

structure WrappedNat where
  val : Nat

instance : Coe WrappedNat Nat where
  coe := WrappedNat.val

def keepNat (n : Nat) : Nat := n

def specimen (w : WrappedNat) (increment : Nat) : Nat :=
  keepNat (/-<arg>-/w/-</arg>-/)

-- CHECK
#eval (specimen ⟨2⟩ 3, specimen ⟨5⟩ 4)

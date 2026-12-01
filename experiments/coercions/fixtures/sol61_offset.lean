import Std

structure TrackOffset where
  forward : Nat
  backward : Nat

instance : Coe TrackOffset Int where
  coe offset := (offset.forward : Int) - (offset.backward : Int)

def distanceFromOrigin (position : Int) : Nat := position.natAbs

def specimen (step : Nat) : Nat :=
  let origin : Int := 12
  let offset : TrackOffset := ⟨step + 1, 4⟩
  let returnOffset : TrackOffset := ⟨offset.backward, offset.forward + 2⟩
  let consume (delta : Int) : Nat := distanceFromOrigin (origin + delta)
  consume (/-<arg>-/offset/-</arg>-/)

-- CHECK
#eval (specimen 2, specimen 8)

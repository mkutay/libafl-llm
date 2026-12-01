import Std

structure RelayState where
  enabled : Bool
  charge : Nat
  threshold : Nat

instance : Coe RelayState Bool where
  coe state := state.enabled && decide (state.threshold ≤ state.charge)

def specimen (charge : Nat) : Nat :=
  let idleCost := charge + 3
  let activeCost := charge * 2 + 11
  let relay : RelayState := ⟨true, charge, 5⟩
  let boosted : RelayState := { relay with charge := charge + 6 }
  let consume (running : Bool) : Nat := if running then activeCost else idleCost
  consume (/-<arg>-/relay/-</arg>-/)

-- CHECK
#eval (specimen 2, specimen 7)

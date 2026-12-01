structure Duration where
  seconds : Nat

instance : Coe Duration Nat where
  coe duration := duration.seconds

def ceilMinutes (seconds : Nat) : Nat :=
  (seconds + 59) / 60

def specimen (baseSeconds : Nat) (includeSetup : Bool) : Nat :=
  let elapsed : Duration := ⟨baseSeconds + if includeSetup then 25 else 0⟩
  ceilMinutes (/-<arg>-/elapsed/-</arg>-/)

-- CHECK
#eval (specimen 46 true, specimen 89 false)

import Init.Data.Option.Coe

def reserve (count : Option Nat) : Nat := count.getD 30 + 2

def specimen (jobs : List Nat) : Nat :=
  let count := jobs.length
  reserve (/-<arg>-/count/-</arg>-/)

-- CHECK
#eval (specimen [], specimen [2, 4, 7])

def stripe (index : Nat) : Nat := index + index / 2

def specimen (index : Fin 8) : Nat :=
  let code := stripe (/-<arg>-/index/-</arg>-/)
  code % 11

-- CHECK
#eval (specimen 2, specimen 7)

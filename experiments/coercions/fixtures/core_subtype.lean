abbrev Channel := { n : Nat // n < 16 }

def register (channelNumber : Nat) : Nat := 100 + 2 * channelNumber

def specimen (active spare : Channel) : Nat :=
  register (/-<arg>-/active/-</arg>-/)

-- CHECK
#eval (specimen ⟨2, by decide⟩ ⟨12, by decide⟩, specimen ⟨9, by decide⟩ ⟨5, by decide⟩)

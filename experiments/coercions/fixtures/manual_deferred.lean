structure DeferredCost where
  force : Unit → Nat

instance : CoeTail Nat DeferredCost where
  coe amount := ⟨fun _ => amount⟩

def settle (invoice : DeferredCost) : Nat := 2 * invoice.force () + 1

def specimen (units unitPrice : Nat) : Nat :=
  let amount := units * unitPrice
  settle (/-<arg>-/amount/-</arg>-/)

-- CHECK
#eval (specimen 2 3, specimen 5 4)

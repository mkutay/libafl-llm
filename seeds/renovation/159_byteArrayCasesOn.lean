-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A recursor applied to a byte array literal eta-expands it. -/
theorem byteArrayCasesOn :
    ByteArray.casesOn (motive := fun _ => Nat) b"abc" (fun d => d.size) = 3 := rfl

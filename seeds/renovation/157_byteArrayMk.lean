-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A byte array literal is equal to the constructor application of its bytes. -/
theorem byteArrayMk : b"\x01\xff" = ByteArray.mk ⟨[1, 255]⟩ := rfl

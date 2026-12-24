-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- The first field of a byte array literal is the array of its bytes. -/
theorem byteArrayData : (b"\x01\xff").data = ⟨[1, 255]⟩ := rfl

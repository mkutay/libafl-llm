-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `ByteArray.size` of the empty byte array literal, exported as `""`. -/
theorem byteArraySizeEmpty : (b"").size = 0 := rfl

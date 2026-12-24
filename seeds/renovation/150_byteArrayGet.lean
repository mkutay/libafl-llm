-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `ByteArray.getAsNat!` of a byte array literal. -/
theorem byteArrayGet : (b"abc").getAsNat! 1 = 98 := rfl

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `ByteArray.getAsNat!` out of bounds is `0`. -/
theorem byteArrayGetOutOfBounds : (b"abc").getAsNat! 3 = 0 := rfl

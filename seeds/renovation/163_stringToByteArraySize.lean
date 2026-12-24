-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- The bytes of a string literal, by `ByteArray.size`. -/
theorem stringToByteArraySize : "aé".toByteArray.size = 3 := rfl

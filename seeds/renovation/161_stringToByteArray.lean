-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- The first field of a string literal is the byte array literal of its UTF-8 encoding. -/
theorem stringToByteArray : "aé".toByteArray = b"a\xc3\xa9" := rfl

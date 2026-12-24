-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `ByteArray.getAsNat!` of a byte array literal at bytes `0x00`, `0x7f`, `0x80` and `0xff`. -/
theorem byteArrayGetHex : (b"\x00\x7f\x80\xff").getAsNat! 3 = 255 := rfl

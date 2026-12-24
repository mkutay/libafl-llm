-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- `decide` of the equality of two byte array literals. -/
theorem byteArrayDecide : decide (b"ab" = b"ab") = true ∧ decide (b"ab" = b"ac") = false :=
  ⟨rfl, rfl⟩

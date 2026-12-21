-- Adapted from Lean Kernel Arena as a standalone file.
-- Kernel Nat-literal subtraction saturating at zero on large numerals.
theorem natSubLit : Nat.sub 1000000 1000001 = 0 := rfl

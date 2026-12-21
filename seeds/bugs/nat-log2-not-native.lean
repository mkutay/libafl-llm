-- Adapted from Lean Kernel Arena as a standalone file.
prelude
import Init.Core

/-! `Nat.log2` reduces by unfolding its definition, not by native literal evaluation. -/
def Nat.log2 : Nat → Nat := fun n => n

namespace T
theorem t : Nat.log2 8 = 8 := rfl
end T

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
structure TwoBool where
  b1 : Bool
  b2 : Bool

/-! A simple product type -/
def twoBool : Type := TwoBool

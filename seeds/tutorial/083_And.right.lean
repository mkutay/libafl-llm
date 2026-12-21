-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Type-checking simple projection functions -/
theorem andLeft {a b : Prop} (self : And a b) : a := self.1
theorem andRight {a b : Prop} (self : And a b) : b := self.2

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Type-checking projection functions  -/
abbrev pprodFst.{u, v} {α : Sort u} {β : Sort v} (self : PProd α β) : α := self.1
abbrev pprodSnd.{u, v} {α : Sort u} {β : Sort v} (self : PProd α β) : β := self.2

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Type-checking projection functions with parameters -/
abbrev prodFst.{u, v} {α : Type u} {β : Type v} (self : Prod α β) : α := self.1
abbrev prodSnd.{u, v} {α : Type u} {β : Type v} (self : Prod α β) : β := self.2

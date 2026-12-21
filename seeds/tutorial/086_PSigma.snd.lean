-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Type-checking dependent projection functions  -/
abbrev psigmaFst.{u, v} {α : Sort u} {β : α → Sort v} (self : PSigma β) : α := self.1
abbrev psigmaSnd.{u, v} {α : Sort u} {β : α → Sort v} (self : PSigma β) : β self.1 := self.2

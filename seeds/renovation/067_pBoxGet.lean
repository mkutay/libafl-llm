-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive PBox (α : Type) : Type where
  | mk (x : α)

/-- Projecting out of a structure with parameters. -/
def pBoxGet : ∀ (α : Type), PBox α → α := fun α b => b.1

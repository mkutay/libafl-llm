-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive LAnd (a b : Prop) : Prop where
  | intro (ha : a) (hb : b)

/-- Projecting a proof out of a proposition with projections. -/
def lAndLeft : ∀ (a b : Prop), LAnd a b → a := fun a b h => h.1

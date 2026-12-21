-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
def levelParamF.{u} : Sort u → Sort u → Sort u := fun α _ => α

/-! Level parameters -/
def levelParams : levelParamF Prop (Prop → Prop) := ∀ p : Prop, p

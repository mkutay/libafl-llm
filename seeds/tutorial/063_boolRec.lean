-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/-! Asserting the type of the generated recursor -/
noncomputable def boolRec.{u} : ∀ {motive : Bool → Sort u} (false : motive false) (true : motive true) (t : Bool), motive t := Bool.rec

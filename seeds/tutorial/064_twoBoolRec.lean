-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
structure TwoBool where
  b1 : Bool
  b2 : Bool

/-! Asserting the type of the generated recursor -/
noncomputable def twoBoolRec.{u} : ∀ {motive : TwoBool → Sort u} (mk : ∀ b1 b2, motive ⟨b1, b2⟩) (x : TwoBool), motive x := TwoBool.rec

-- Adapted from Lean Kernel Arena as a standalone file.
/-! Keeps two proof parameters in their declared order in an inductive constructor result. -/
inductive LALProofParameterSwap (P : Prop) (p q : P) : Type where
  | mk : LALProofParameterSwap P p q

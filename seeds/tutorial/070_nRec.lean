-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive N : Type where
  | zero : N
  | succ : N → N

/-! Asserting the type of the generated recursor -/
noncomputable def nRec.{u}  : ∀ {motive : N → Sort u} (zero : motive N.zero) (succ : (a : N) → motive a → motive a.succ) (t : N), motive t := @N.rec

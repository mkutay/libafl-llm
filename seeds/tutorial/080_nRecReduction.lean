-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive N : Type where
  | zero : N
  | succ : N → N

noncomputable def N.add : N → N → N :=
  N.rec (fun m => m) (fun _ ih m => (ih m).succ)

/-! A proof relying on the reduction behavior of N.rec -/
theorem nRecReduction :
  (∀ m, N.add N.zero m = m) ∧
  (∀ n m, N.add (N.succ n) m = N.succ (N.add n m)) := by
  unfold N.add;
  constructor <;> intros <;> rfl

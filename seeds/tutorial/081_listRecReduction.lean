-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
noncomputable def myListApped {α : Type} (xs ys : List α) : List α :=
  List.recOn xs ys (fun x _ ih => x :: ih)

/-! Reduction behavior of `List.rec` -/
theorem listRecReduction : ∀ {α : Type} (xs ys : List α),
  (myListApped [] ys = ys) ∧
  (∀ x xs, myListApped (x :: xs) ys = x :: myListApped xs ys) := by
  intros; unfold myListApped; constructor <;> intros <;> rfl

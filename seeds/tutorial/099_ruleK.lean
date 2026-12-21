-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Rule k for `Eq`:
The recursor reduces even if the major argument is not a constructor,
as long replacing the major argument with a constructor is type correct.
-/
theorem ruleK : ∀ (h : true = true) (a : Bool),
  Eq.rec (motive := fun _ _ => Bool) a h = a :=
  fun _ a => Eq.refl a

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Type checking a dependent let
-/
def letTypeDep : ∀ x : Prop, Prop := let -nondep x : Type := Prop; fun y : x => y

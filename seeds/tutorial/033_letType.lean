-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Type checking a non-dependent let
-/
def letType : Type := let -nondep x : Type := Prop; x

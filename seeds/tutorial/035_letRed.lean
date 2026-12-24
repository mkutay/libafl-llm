-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
/--
Reducing a let
-/
def letRed : (let -nondep x : Type := Prop; x) := ∀ p : Prop, p

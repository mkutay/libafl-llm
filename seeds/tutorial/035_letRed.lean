-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
axiom aProp : Prop

/--
Reducing a let
-/
def letRed : (let x : Type := Prop; x) := aProp

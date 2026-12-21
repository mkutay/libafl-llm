-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
axiom aDepProp : Type → Prop

axiom mkADepProp : ∀ t, aDepProp t

/--
Type checking a dependent let
-/
def letTypeDep : aDepProp Prop :=
  let x : Type := Prop
  mkADepProp x

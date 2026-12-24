-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive LBool : Type where
  | t
  | f

/--
A type in `Type` with large elimination can be eliminated into `Type`; this uses the reduction rule
of its recursor.
-/
def lBoolElim : Eq (@LBool.rec (fun _ => Type) Nat Bool LBool.t) Nat := rfl

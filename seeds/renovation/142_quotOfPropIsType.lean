-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- A quotient of a proposition is a type ([Lean PR #15023](https://github.com/leanprover/lean4/pull/15023)). -/
def quotOfPropIsType : Type := Quot (fun a b : True => True)

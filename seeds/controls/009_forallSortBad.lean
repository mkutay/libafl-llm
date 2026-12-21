-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-! The binding domain of a forall has to be a sort -/
set_option debug.skipKernelTC true in
run_cmd Lean.Elab.Command.liftTermElabM do
  let arrow (dom codom : Lean.Expr) : Lean.Expr := Lean.mkForall `x .default dom codom
  Lean.addDecl (.defnDecl {
    name := `forallSortBad
    levelParams := []
    type := .sort 0
    value := arrow (Lean.mkApp2 (Lean.mkConst ``id [2]) (.sort 1) (.sort 0)) <|
      arrow (.bvar 0) <| arrow (.bvar 0) <| .bvar 1
    hints := .opaque
    safety := .safe
  })

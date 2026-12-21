-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-! Mismatched types -/
set_option debug.skipKernelTC true in
run_cmd Lean.Elab.Command.liftTermElabM do
  Lean.addDecl (.defnDecl {
    name := `badDef
    levelParams := []
    type := .sort 0
    value := .sort 1
    hints := .opaque
    safety := .safe
  })

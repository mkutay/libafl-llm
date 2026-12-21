-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-! Duplicate universe parameters -/
set_option debug.skipKernelTC true in
run_cmd Lean.Elab.Command.liftTermElabM do
  Lean.addDecl (.defnDecl {
    name := `tut06_bad01
    levelParams := [`u, `u]
    type := .sort 1
    value := .sort 0
    hints := .opaque
    safety := .safe
  })

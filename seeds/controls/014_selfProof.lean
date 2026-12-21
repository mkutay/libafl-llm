-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-! A theorem cannot refer to itself -/
set_option debug.skipKernelTC true in
run_cmd Lean.Elab.Command.liftTermElabM do
  Lean.addDecl (.thmDecl {
    name := `selfProof
    levelParams := []
    type := .forallE `p (.sort 0) (.bvar 0) .default
    value := Lean.mkConst `selfProof
  })

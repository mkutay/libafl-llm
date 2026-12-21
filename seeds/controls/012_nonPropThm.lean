-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-! The type of a theorem has to be a proposition -/
set_option debug.skipKernelTC true in
run_cmd Lean.Elab.Command.liftTermElabM do
  Lean.addDecl (.thmDecl {
    name := `nonPropThm
    levelParams := []
    type := .sort 0
    value := Lean.mkForall `x .default (.sort 0) (.bvar 0)
  })

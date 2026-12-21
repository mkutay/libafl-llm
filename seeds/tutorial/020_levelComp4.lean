-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

-- Elaborating imax u 0 simplifies it to 0. Arena retains the parameter u.
run_cmd Lean.Elab.Command.liftTermElabM do
  Lean.addDecl (.defnDecl {
    name := `levelComp4
    levelParams := [`u]
    type := .sort 1
    value := .sort (Lean.mkLevelIMax' (.param `u) .zero)
    hints := .opaque
    safety := .safe
  })

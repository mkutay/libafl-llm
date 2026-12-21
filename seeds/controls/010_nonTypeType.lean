-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

def constType : Type → Type → Type := fun x _ => x

/-! The type of a declaration has to be a type, not some other expression -/
set_option debug.skipKernelTC true in
run_cmd Lean.Elab.Command.liftTermElabM do
  Lean.addDecl (.defnDecl {
    name := `nonTypeType
    levelParams := []
    type := Lean.mkConst ``constType
    value := .sort 0
    hints := .opaque
    safety := .safe
  })

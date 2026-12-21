-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-! Some level computation -/
run_cmd Lean.Elab.Command.liftTermElabM do
  let decl : Lean.Declaration :=
    (.defnDecl {
       name := `levelComp1
       levelParams := []
       type := .sort 1
       value := .sort (.imax 1 0)
       hints := .opaque
       safety := .safe
     })
  Lean.addDecl decl

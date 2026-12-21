-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-! Some level computation -/
run_cmd Lean.Elab.Command.liftTermElabM do
  let decl : Lean.Declaration :=
    (.defnDecl {
       name := `levelComp2
       levelParams := []
       type := .sort 2
       value := .sort (.imax 0 1)
       hints := .opaque
       safety := .safe
     })
  Lean.addDecl decl

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-!
Level equality: `max` absorption (`max u (max u v) ≈ max u v`).
-/
run_cmd Lean.Elab.Command.liftTermElabM do
  let decl : Lean.Declaration :=
    (.defnDecl {
      name := `levelMaxAbsorb
      levelParams := [`u, `v]
      type := .sort (.succ (.max (.param `u) (.param `v)))
      value := .sort (.max (.param `u) (.max (.param `u) (.param `v)))
      hints := .opaque
      safety := .safe
    })
  Lean.addDecl decl

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

/-!
Level equality: `max` is idempotent (`max u u ≈ u`).
-/
run_cmd Lean.Elab.Command.liftTermElabM do
  let decl : Lean.Declaration :=
    (.defnDecl {
      name := `levelMaxIdem
      levelParams := [`u]
      type := .sort (.succ (.param `u))
      value := .sort (.max (.param `u) (.param `u))
      hints := .opaque
      safety := .safe
    })
  Lean.addDecl decl

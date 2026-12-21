-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

open Lean Elab Term

-- Arena keeps w as a parameter even though the motive returns Sort u.
universe u v w
set_option hygiene false in
run_cmd Command.liftTermElabM do
  let type ← elabType (← `(∀ (α : Type u) (β : Type v) {motive : Prod α β → Sort u}
    (mk : ∀ p q, motive (.mk p q)) (x : Prod α β), motive x))
  synthesizeSyntheticMVarsNoPostponing
  addDecl (.defnDecl {
    name := `prodRec
    levelParams := [`u, `v, `w]
    type := ← instantiateMVars type
    value := mkConst ``Prod.rec [.param `u, .param `u, .param `v]
    hints := .opaque
    safety := .safe
  })

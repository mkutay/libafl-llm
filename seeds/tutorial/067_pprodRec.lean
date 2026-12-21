-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

open Lean Elab Term

-- Arena keeps w as a parameter even though the motive returns Sort u.
universe u v w
set_option hygiene false in
run_cmd Command.liftTermElabM do
  let type ← elabType (← `(∀ (α : Sort u) (β : Sort v) {motive : PProd α β → Sort u}
    (mk : ∀ p q, motive (.mk p q)) (x : PProd α β), motive x))
  synthesizeSyntheticMVarsNoPostponing
  addDecl (.defnDecl {
    name := `pprodRec
    levelParams := [`u, `v, `w]
    type := ← instantiateMVars type
    value := mkConst ``PProd.rec [.param `u, .param `u, .param `v]
    hints := .opaque
    safety := .safe
  })

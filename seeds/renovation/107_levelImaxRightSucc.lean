-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! `imax u (v + 1) = max u (v + 1)`: the right operand of `imax` is nonzero. -/
-- Declared directly, because elaboration would simplify the level.
run_cmd liftCoreM <| addDecl <| .defnDecl {
  name := `levelImaxRightSucc
  levelParams := [`u, `v]
  type := .sort (.succ (.max (.param `u) (.succ (.param `v))))
  value := .sort (.imax (.param `u) (.succ (.param `v)))
  hints := .opaque
  safety := .safe }

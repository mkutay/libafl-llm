-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! `imax u (max v (w + 1)) = max u (max v (w + 1))`: the right operand of `imax` is nonzero, as one side of its `max` is. -/
-- Declared directly, because elaboration would simplify the level.
run_cmd liftCoreM <| addDecl <| .defnDecl {
  name := `levelImaxRightMaxSucc
  levelParams := [`u, `v, `w]
  type := .sort (.succ (.max (.param `u) (.max (.param `v) (.succ (.param `w)))))
  value := .sort (.imax (.param `u) (.max (.param `v) (.succ (.param `w))))
  hints := .opaque
  safety := .safe }

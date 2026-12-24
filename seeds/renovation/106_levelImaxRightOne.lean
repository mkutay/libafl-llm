-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
import Lean
open Lean Elab Command

/-! `imax u 1 = max u 1`: the right operand of `imax` is nonzero. -/
-- Declared directly, because elaboration would simplify the level.
run_cmd liftCoreM <| addDecl <| .defnDecl {
  name := `levelImaxRightOne
  levelParams := [`u]
  type := .sort (.succ (.max (.param `u) 1))
  value := .sort (.imax (.param `u) 1)
  hints := .opaque
  safety := .safe }

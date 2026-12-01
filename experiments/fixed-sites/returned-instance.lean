import Lean

/-! Finds a returned `inferInstance` in a term for the fixed scoped-instance experiment. -/

open Lean

structure Lookup where
  start : Nat
  stop : Nat
  withinBoundary : Bool
  deriving ToJson

structure ParsedBody where
  parsed : Bool
  returned : Option Lookup
  deriving ToJson

/-- Follow only syntax that returns its continuation. Inspecting arbitrary terms would
confuse lookups in initializers, other branches or discarded subterms with the result. -/
partial def returnedLookup (stx : Syntax) (withinBoundary := true) : Option Lookup := do
  let kind := stx.getKind
  if stx.isIdent && stx.getId == `inferInstance then
    let .original _ start _ stop := stx.getHeadInfo | none
    some ⟨start.byteIdx, stop.byteIdx, withinBoundary⟩
  else if kind == ``Parser.Term.open then
    returnedLookup stx[3] (withinBoundary && stx[1].isOfKind ``Parser.Command.openScoped)
  else if kind == ``Parser.Term.letI then
    -- The protected arm uses anonymous declarations, so the binder cannot shadow the lookup.
    let binder := stx[2][0][0][0]
    let anonymous := stx[2][0].isOfKind ``Parser.Term.letIdDecl &&
      binder.isOfKind `hygieneInfo
    returnedLookup stx[4] (withinBoundary && anonymous && stx[1][0].getNumArgs == 0)
  else if kind == ``Parser.Term.let then
    returnedLookup stx[4] false
  else if kind == ``Parser.Term.paren || kind == ``Parser.Term.typeAscription then
    returnedLookup stx[1] false
  else
    none

unsafe def main : IO Unit := do
  let input ← (← IO.getStdin).readToEnd
  let bodies : Array String ← IO.ofExcept (Json.parse input >>= fromJson?)
  enableInitializersExecution
  let env ← importModules #[{ module := `Lean }] {} (loadExts := true)
  let results := bodies.map fun body =>
    match Parser.runParserCategory env `term body with
    | .ok stx => (⟨true, returnedLookup stx⟩ : ParsedBody)
    | .error _ => ⟨false, none⟩
  IO.println (toJson results).compress

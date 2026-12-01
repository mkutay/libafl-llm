import Lean

open Lean

partial def excluded (stx : Syntax) : Bool :=
  match stx with
  | .atom _ token => #["sorry", "admit", "set_option", "run_tac"].contains token
  | .ident _ _ id _ => id.eraseMacroScopes == `sorryAx
  | .node _ _ args => args.any excluded
  | .missing => true

/-- The supplied parentheses must form one type-ascription node around the reply.
Breaking out of the retained argument to build a larger application fails this check. -/
def retainedAscription (env : Environment) (body : String) : Bool :=
  match Parser.runParserCategory env `term ("(" ++ body ++ ")") with
  | .ok stx => stx.isOfKind ``Parser.Term.typeAscription && !excluded stx
  | .error _ => false

unsafe def main : IO Unit := do
  let input ← (← IO.getStdin).readToEnd
  let bodies : Array String ← IO.ofExcept (Json.parse input >>= fromJson?)
  enableInitializersExecution
  let env ← importModules #[{module := `Lean}] {} (loadExts := true)
  let rows := bodies.map fun body =>
    match Parser.runParserCategory env `term body with
    | .error _ => if retainedAscription env body then "retained_ascription" else "invalid_term_syntax"
    | .ok stx => if excluded stx then "excluded_syntax" else "term"
  IO.println (toJson rows).compress

/- Prints terms for the model and reads its replies. -/
module
public import Lean

public section

open Lean Elab Term Meta

namespace Worker

/-- Prints `e` with every detail except private prefixes. With them, a private
name does not read back as one identifier. -/
def printExpr (e : Expr) (limit : Nat) : TermElabM String :=
  withOptions (fun o => (o.setBool `pp.all true).setBool `pp.privateNames false) do
    let t <- withReducible (PrettyPrinter.delab e)
    let s := (<- PrettyPrinter.ppTerm t).pretty 1000000
    if s.utf8ByteSize > limit then throwError "field too long"
    return s

/-- Why a reply does not replace a term. -/
inductive Refusal where
  | invalid : String -> Refusal
  | outOfScope : String -> Refusal
  | unchanged
  deriving ToJson

/-- Lean tags the errors for unknown identifiers and constants. -/
def classify (msg : MessageData) : TermElabM Refusal := do
  let text := (<- (<- addMessageContext msg).toString).take 300 |>.toString
  return if msg.hasTag (fun tag => tag == unknownIdentifierMessageTag) then
    .outOfScope text
  else .invalid text

/-- Parses `src` as one term, with the text that Lean read. Models often add its
type, as in `e : T`, which Lean reads only in parentheses. -/
def parseTerm (env : Environment) (src : String) : Option (Prod Syntax String) :=
  match Parser.runParserCategory env `term src with
  | .ok stx => some (stx, src)
  | .error _ =>
    let text := s!"({src}\n)"
    (Parser.runParserCategory env `term text).toOption.filter
      (fun stx => stx.isOfKind ``Parser.Term.typeAscription) |>.map (fun stx => (stx, text))

/-- Elaborates `src` under the locals `xs` with no expected type: the checkers
decide whether it fits the site. Lean binds an undeclared universe name as it
would an auto-bound one, but no undeclared local, so the scope check below
refuses both. Exceeding a limit makes the term invalid. Lean reads the reply as a
source of its own, so its messages point into it. -/
def readTerm (xs : Array Expr) (src : String) : TermElabM (Except Refusal Expr) := do
  let some (stx, text) := parseTerm (<- getEnv) src
    | return .error (.invalid "expected one Lean term")
  let params <- getLevelNames
  let elaborate : TermElabM (Except Refusal Expr) :=
    withTheReader Core.Context (fun ctx => {ctx with fileMap := FileMap.ofString text}) <|
    withReader (fun ctx => {ctx with
      autoBoundImplicitContext := some {autoImplicitEnabled := true}
      autoBoundImplicitForbidden := fun _ => true}) do
    let e <- instantiateMVars (<- elabTermAndSynthesize stx none)
    if let some msg := (<- Core.getMessageLog).toList.find? (fun msg => msg.severity == .error) then
      return .error (<- classify msg.data)
    return .ok e
  let e <- match <- tryCatchRuntimeEx elaborate (fun ex => .error <$> classify ex.toMessageData) with
    | .ok e => pure e
    | .error refusal => return .error refusal
  if e.hasSorry || e.hasMVar || e.hasLooseBVars then
    return .error (.invalid "incomplete term")
  let closed := e.abstract xs
  if closed.hasFVar || (collectLevelParams {} closed).params.any (fun u => !params.contains u) then
    return .error (.outOfScope "free variable or universe outside the site")
  let env <- getEnv
  if closed.getUsedConstants.any (fun n => (env.find? n).all ConstantInfo.isUnsafe) then
    return .error (.outOfScope "constant unavailable to a safe declaration")
  return .ok closed

partial def stripMetadata (e : Expr) : Expr :=
  e.replace fun
    | .mdata _ b => some (stripMetadata b)
    | _ => none

/-- Equal up to binder names, binder annotations and metadata. -/
def same (a b : Expr) : Bool :=
  (stripMetadata a).eqv (stripMetadata b)

/-- Runs `task` in `env`, where names resolve in the namespace and open declarations
of `scope`. -/
def runTerm (env : Environment) (scope : Command.Scope) (name : Name) (params : List Name)
    (task : TermElabM alpha) : IO (Prod alpha Environment) := do
  let opts := (({} : Options).setBool `autoImplicit false).setBool `Elab.async false
    |>.setBool `checkBinderAnnotations false |>.set `maxRecDepth (1024 : Nat)
  let (result, state, _, _) <- (withoutErrToSorry <| withoutAutoBoundImplicit <|
    withDeclName name <| withLevelNames params task).toIO
    {fileName := "<replacement>", fileMap := default, options := opts,
     currNamespace := scope.currNamespace, openDecls := scope.openDecls} {env} {} {} {} {}
  return (result, state.env)

end Worker

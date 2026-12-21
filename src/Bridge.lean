/- Persistent frontend for independent Lean source files and term requests. -/
module
import Lean
import LeanExport.Basic
import all LeanExport.Parse

open Lean Elab Term

namespace Bridge

structure Request where
  target : Nat
  binders : Array Nat
  original : Nat
  expected : Nat
  dependencies : Array Nat
  reply : Option String
  deriving FromJson

structure Seed where
  grammar : Environment
  env : Environment
  declared : Std.HashSet Name
  rows : LeanExport.Parse.State
  params : List Name

def tag (k : String) (v : Json) := Json.mkObj [(k,v)]

def parts : Name → Array Json
  | .anonymous => #[]
  | .str p s => (parts p).push (tag "Str" (toJson s))
  | .num p n => (parts p).push (tag "Num" (toJson n))

-- Emit postorder nodes so that a long application spine does not require
-- deeply nested JSON. Binder names are immaterial to the export writer.
abbrev Encode := StateT (Array Json) (Except String)

def emit (node : Json) : Encode Unit := do
  if (← get).size >= 16384 then throw "expression too large"
  modify (·.push node)

partial def level (u : Level) (depth : Nat := 0) : Encode Unit := do
  if depth >= 64 then throw "universe too deep"
  match u with
  | .zero => emit (toJson "zero")
  | .param n => emit (tag "param" (toJson (parts n)))
  | .succ v => level v (depth+1); emit (toJson "succ")
  | .max a b | .imax a b =>
    level a (depth+1)
    level b (depth+1)
    emit (toJson (if u.isMax then "max" else "imax"))
  | .mvar _ => throw "unresolved universe"

partial def encode (e : Expr) (depth : Nat := 0) : Encode Unit := do
  if depth >= 256 then throw "expression too deep"
  let child := fun x => encode x (depth+1)
  match e with
  | .bvar i => emit (tag "bvar" (toJson i))
  | .sort u => level u; emit (toJson "sort")
  | .const n us =>
    for u in us do level u
    emit (tag "const" (toJson (parts n, us.length)))
  | .app f a => child f; child a; emit (toJson "app")
  | .lam _ t b bi | .forallE _ t b bi =>
    child t
    child b
    let info := match bi with
      | .default => "default"
      | .implicit => "implicit"
      | .strictImplicit => "strictImplicit"
      | .instImplicit => "instImplicit"
    emit (tag (if e.isLambda then "lam" else "pi") (toJson info))
  | .letE _ t v b nd =>
    child t
    child v
    child b
    emit (tag "let" (toJson nd))
  | .lit (.natVal v) => emit (tag "nat" (toJson (toString v)))
  | .lit (.strVal v) => emit (tag "str" (toJson v))
  | .proj n i v => child v; emit (tag "proj" (toJson (parts n,i)))
  | .mdata _ v => child v
  | _ => throw "open expression"

-- Permit data terms only: core syntax and Init notation that expands to
-- ordinary terms. In particular no tactics, quotations, commands, auxiliary
-- declarations (`match`, `let rec`), arbitrary elaborators or synthetic
-- holes. A hole `_` names an unused binder
-- or must be solved by unification, since `readTerm` rejects an incomplete
-- term. Inspect the parsed tree before elaboration.
partial def permitted : Syntax → Bool
  | .missing => false
  | .ident .. | .atom .. => true
  | .node _ k args =>
    let allowed := [`null, `hygieneInfo, `num, `scientific, `char, `str, `rawNatLit, `fieldIdx,
      `«term_+_», `«term_-_», `«term_*_», `«term_/_», `«term_%_», `«term_^_», `«term_++_»,
      `«term_=_», `«term_≠_», `«term_==_», `«term_<_», `«term_>_», `«term_≤_», `«term_≥_»,
      `«term_∧_», `«term_∨_», `«term¬_», `«term_↔_», `«term_∘_», `«term_×_», `«term-_»,
      `«term_<|_», `«term_|>_», `«term_$__», `termIfThenElse, `termDepIfThenElse,
      `Lean.binderIdent, `Lean.Parser.Term.anonymousCtor, `Lean.Parser.Term.show,
      `Lean.Parser.Term.fromTerm,
      `Lean.Parser.Level.addLit, `Lean.Parser.Level.imax, `Lean.Parser.Level.max,
      `Lean.Parser.Level.paren, `Lean.Parser.Term.app, `Lean.Parser.Term.arrow,
      `Lean.Parser.Term.basicFun, `Lean.Parser.Term.depArrow, `Lean.Parser.Term.explicit,
      `Lean.Parser.Term.explicitBinder, `Lean.Parser.Term.explicitUniv, `Lean.Parser.Term.forall,
      `Lean.Parser.Term.fun, `Lean.Parser.Term.hole, `Lean.Parser.Term.hygienicLParen,
      `Lean.Parser.Term.implicitBinder,
      `Lean.Parser.Term.instBinder, `Lean.Parser.Term.strictImplicitBinder,
      `Lean.Parser.Term.let, `Lean.Parser.Term.have, `Lean.Parser.Term.letConfig,
      `Lean.Parser.Term.letDecl, `Lean.Parser.Term.letId, `Lean.Parser.Term.letIdDecl,
      `Lean.Parser.Term.paren, `Lean.Parser.Term.proj, `Lean.Parser.Term.prop,
      `Lean.Parser.Term.sort, `Lean.Parser.Term.type, `Lean.Parser.Term.typeAscription,
      `Lean.Parser.Term.typeSpec]
    allowed.contains k && args.all permitted

/-- If the export declares a structure before the target but not one of its
projection functions, an application of that function becomes the primitive
projection that defines it. Lean elaborates `x.1` the same way for a structure
without projection functions. -/
def primitiveProjections (seed : Seed) (e : Expr) : CoreM Expr :=
  Core.transform e (post := fun e => do
    let .const name _ := e.getAppFn | return .done e
    if seed.declared.contains name then return .done e
    let some info := seed.env.getProjectionFnInfo? name | return .done e
    let args := e.getAppArgs
    let some s := args[info.numParams]? | return .done e
    let some (.ctorInfo ctor) := seed.env.find? info.ctorName | return .done e
    unless seed.declared.contains ctor.induct do return .done e
    return .done (mkAppRange (.proj ctor.induct info.i s) (info.numParams + 1) args.size args))

def readTerm (seed : Seed) (xs : Array Expr) (src : String) : TermElabM Json := do
  let .ok stx := Parser.runParserCategory seed.grammar `term src | throwError "expected one Lean term"
  unless permitted stx do throwError "unsupported Lean syntax"
  -- Supply no expected type. The checker judges the edited declaration.
  let e ← instantiateMVars (← elabTermAndSynthesize stx none)
  if e.hasSorry || e.hasMVar || e.hasLooseBVars then throwError "incomplete term"
  let closed := e.abstract xs
  if closed.hasFVar || (collectLevelParams {} e).params.any (!seed.params.contains ·) then
    throwError "out of scope"
  match (encode (← primitiveProjections seed closed)).run #[] with
  | .ok (_, nodes) => return .arr nodes
  | .error msg => throwError msg

-- Delaborate with a fresh name supply distinct from the local variables.
def printExpr (seed : Seed) (ctx : LocalContext) (e : Expr) (limit : Nat) : IO String := do
  let opts := ({} : Options).setBool `pp.all true
  let delab : MetaM Term := do
    let clean := ctx.sanitizeNames.run' {options := opts}
    Meta.withLCtx' clean do Meta.withReducible <| PrettyPrinter.delab e
  let (t, _) ← ((withOptions (fun _ => opts) delab).run' {lctx := ctx} {}).toIO
    {fileName := "term", fileMap := default} {env := seed.env, ngen := {namePrefix := `_pp_uniq}}
  let (fmt, _) ← (withOptions (fun _ => opts) (PrettyPrinter.ppTerm t)).toIO
    {fileName := "format", fileMap := default} {env := seed.grammar}
  let s := fmt.pretty 1000000
  if s.utf8ByteSize > limit then throw (IO.userError "field too long")
  return s

def universes (ps : List Name) (indent := "") : String :=
  if ps.isEmpty then "" else indent ++ "universe " ++ String.intercalate " " (ps.map toString) ++ "\n"

def signature (seed : Seed) (index : Nat) : IO String := do
  let some name := seed.rows.nameMap[index]? | throw (IO.userError "missing name")
  let some info := seed.rows.constMap[name]? | throw (IO.userError "missing dependency")
  unless seed.env.contains name do throw (IO.userError "dependency unavailable")
  let ty ← printExpr seed {} info.type 400
  let ps := info.levelParams
  let levels := if ps.isEmpty then "" else ".{" ++ String.intercalate ", " (ps.map toString) ++ "}"
  return "section\n" ++ universes ps "  " ++ s!"  #check (@{name}{levels} : {ty})\nend\n\n"

def binderText (n : Name) (bi : BinderInfo) (t : String) : String :=
  let (l,r) := match bi with
    | .default => ("(", ")")
    | .implicit => ("{", "}")
    | .strictImplicit => ("⦃", "⦄")
    | .instImplicit => ("[", "]")
  " " ++ l ++ n.toString ++ " : " ++ t ++ r

def atSite (seed : Seed) (req : Request) : TermElabM Json := do
  let row := fun (i : Nat) => do
    let some e := seed.rows.exprMap[i]? | throwError "missing expression"
    pure e
  let rec loop (i : Nat) (xs : Array Expr) (locals : String) : TermElabM Json := do
    if h : i < req.binders.size then
      let n := Name.mkSimple s!"x{i+1}"
      if seed.env.contains n || seed.params.contains n then throwError "ambiguous local"
      let (ty,bi,value) ← match ← row req.binders[i] with
        | .lam _ t _ bi | .forallE _ t _ bi => pure (t,bi,none)
        | .letE _ t v _ nd => pure (t,.default,some (v,nd))
        | _ => throwError "not a binder"
      let t := ty.instantiateRev xs
      let decl ← if req.reply.isSome then pure "" else
        binderText n bi <$> printExpr seed (← getLCtx) t 400
      let k := fun x => loop (i+1) (xs.push x) (locals ++ decl)
      if let some (v,nd) := value then
        return ← Meta.withLetDecl n t (v.instantiateRev xs) k (nondep := nd)
      return ← Meta.withLocalDecl n bi t k
    if let some src := req.reply then return tag "term" (← readTerm seed xs src)
    let ctx ← getLCtx
    let raw ← printExpr seed ctx ((← row req.original).instantiateRev xs) 1200
    let expected ← printExpr seed ctx ((← row req.expected).instantiateRev xs) 600
    let rhs := if raw.startsWith "fun " then "@(" ++ raw ++ ")" else raw
    let term ← readTerm seed xs rhs
    let mut context := ""
    for index in req.dependencies do
      context := context ++ (← signature seed index)
    let decls := universes seed.params ++ (if locals.isEmpty then "" else "variable" ++ locals ++ "\n")
    if !decls.isEmpty then context := context ++ decls ++ "\n"
    context := context ++ "-- Expected type of the replacement\n#check (" ++ expected ++ ")\n\n"
    return Json.mkObj [("original", toJson rhs), ("context", toJson context), ("term", term)]
  loop 0 #[] ""

def handle (seed : Seed) (req : Request) : IO Json := do
  let opts := (({} : Options).setBool `autoImplicit false).setBool `Elab.async false
    |>.setBool `checkBinderAnnotations false
  let task := withoutErrToSorry <| withoutAutoBoundImplicit <| withLevelNames seed.params <| atSite seed req
  try
    let (r,s,_,_) ← task.toIO {fileName := "term", fileMap := default, options := opts}
      {env := seed.env} {} {} {} {}
    if s.messages.hasErrors then return tag "error" (toJson "elaboration failed")
    return r
  catch e => return tag "error" (toJson (e.toString.take 300).toString)

-- Exports keep borrow annotations and other metadata differently from Init.
partial def strip (e : Expr) : Expr :=
  e.replace fun
    | .mdata _ b => some (strip b)
    | _ => none

/-- The declaration that adds `info` once its dependencies are present, or
`none` for constructors and recursors, which their inductive generates. -/
def declaration (consts : Std.HashMap Name ConstantInfo) : ConstantInfo → Option Declaration
  | .defnInfo v => some (.defnDecl v)
  | .thmInfo v => some (.thmDecl v)
  | .opaqueInfo v => some (.opaqueDecl v)
  | .axiomInfo v => some (.axiomDecl v)
  | .quotInfo _ => some .quotDecl
  | .inductInfo v => do
    -- A mutual block is added once, at its first type.
    guard (v.all.head? == some v.name)
    let types ← v.all.mapM fun n => do
      let .inductInfo t ← consts[n]? | none
      let ctors ← t.ctors.mapM fun c => do
        let .ctorInfo k ← consts[c]? | none
        pure ({name := c, type := k.type} : Constructor)
      pure ({name := n, type := t.type, ctors} : InductiveType)
    some (.inductDecl v.levelParams v.numParams types v.isUnsafe)
  | .ctorInfo _ | .recInfo _ => none

def sites (init : Environment) (requests : Array Request) : IO Json := do
  let (_,rows) ← IO.FS.withFile "parent.ndjson" .read fun h =>
    LeanExport.Parse.M.run LeanExport.Parse.parseFile (.ofHandle h)
  let mut groups : Std.HashMap Name (Array (Nat × Request)) := {}
  for req in requests, i in [:requests.size] do
    let some name := rows.nameMap[req.target]? | throw (IO.userError "missing target name")
    groups := groups.insert name ((groups.getD name #[]).push (i, req))

  -- Extend Init with the export's declarations in order; each target sees only
  -- those before it. Init supplies the constants it shares with the export, and
  -- Rust's scope check rejects any constant the export does not declare before
  -- the target. A prelude file can define its own version of an Init constant,
  -- even with the same type. In that case replay only the export prefix.
  let mut results := Array.replicate requests.size Json.null
  let mut env := init
  let mut declared : Std.HashSet Name := {}
  let mut useInit := true
  let mut kernel := (← mkEmptyEnvironment).toKernelEnv
  -- Constants not yet in `kernel`: all of them while Init is in use.
  let mut pending : Std.HashMap Name ConstantInfo := {}
  for name in rows.constOrder do
    let info := rows.constMap[name]!
    if let some group := groups[name]? then
      if init.contains name then useInit := false
      if !useInit then
        kernel ← kernel.replay pending
        pending := {}
        env := Environment.ofKernelEnv kernel
      if env.contains name then
        throw (IO.userError s!"target visible: {name}")
      let seed : Seed := {grammar := init, env, declared, rows, params := info.levelParams}
      for (i, req) in group do
        results := results.set! i (← handle seed req)
      groups := groups.erase name
      if groups.isEmpty then break
    declared := declared.insert name
    if [`Quot.mk, `Quot.lift, `Quot.ind].contains name then continue
    pending := pending.insert name info
    unless useInit do continue
    match init.find? name with
    | some original =>
      if original.levelParams != info.levelParams || strip original.type != strip info.type ||
          original.value?.map strip != info.value?.map strip then
        useInit := false
    | none =>
      -- Like `Kernel.Environment.replay`, leave out unsafe and partial constants.
      if info.isUnsafe || info.isPartial then continue
      let some decl := declaration rows.constMap info | continue
      match env.addDeclCore 0 0 decl none (doCheck := false) with
      | .ok next => env := next
      | .error e => throw (IO.userError s!"cannot add {name}: {← (e.toMessageData {}).toString}")
  unless groups.isEmpty do throw (IO.userError "missing target declaration")
  return tag "results" (toJson results)

structure Source where
  name : String
  text : String
  deriving FromJson

-- Cache only the state before the first command. Even files with the same
-- declarations must elaborate independently, with their own import headers.
abbrev Headers := IO.Ref (Std.HashMap (Bool × Array Import) Environment)

def checkMessages (messages : MessageLog) : IO Unit := do
  if messages.hasErrors then
    let errors ← (messages.toList.filter (·.severity == .error)).mapM (·.toString)
    throw (IO.userError (String.intercalate "\n" errors))

def exportSource (headers : Headers) (src : Source) : IO Json := do
  let ctx := Parser.mkInputContext src.text (src.name ++ ".lean")
  let (header, parser, messages) ← Parser.parseHeader ctx
  checkMessages messages
  let key := (HeaderSyntax.isModule header, HeaderSyntax.imports header)
  let opts := ({} : Options).setBool `Elab.async false
  let base ← match (← headers.get)[key]? with
    | some env => pure env
    | none => do
      -- Lean resets this flag after each import. All headers load serially.
      unsafe enableInitializersExecution
      let (env, msgs) ← processHeader header opts messages ctx (mainModule := `Seed)
      checkMessages msgs
      headers.modify (·.insert key env)
      pure env
  let state ← IO.processCommands ctx parser (Command.mkState base {} opts)
  checkMessages state.commandState.messages
  let env := state.commandState.env
  -- Use elaboration order, not the hash table order of env.constants.
  let roots := (← env.getLocalConstantInfos).filterMap fun info =>
    if info.name.isInternal || info.isUnsafe then none else some info.name
  if roots.isEmpty then throw (IO.userError "no exportable declarations")
  IO.FS.withFile "seed.ndjson" .write fun h =>
    IO.withStdout (.ofHandle h) (LeanExport.dumpEnv env (some roots.toList))
  return tag "roots" (toJson (roots.map parts))

def dispatch (init : Environment) (headers : Headers) (line : String) : IO Json := do
  let msg ← IO.ofExcept (Json.parse line)
  if let .ok src := msg.getObjVal? "source" then
    return ← exportSource headers (← IO.ofExcept (fromJson? src))
  sites init (← IO.ofExcept (msg.getObjValAs? (Array Request) "sites"))

public def run : IO Unit := do
  initSearchPath (← findSysroot)
  unsafe enableInitializersExecution
  let init ← importModules #[{module := `Init}] {} (loadExts := true)
  let headers ← IO.mkRef {}
  let input ← IO.getStdin
  let output ← IO.getStdout
  -- Commands must neither consume requests nor write to the protocol stream.
  let empty ← IO.mkRef { : IO.FS.Stream.Buffer }
  IO.withStdin (.ofBuffer empty) <| IO.withStdout (← IO.getStderr) do
    repeat
      let line ← input.getLine
      if line.isEmpty then break
      let result ← try dispatch init headers line
                   catch e => pure (tag "error" (toJson e.toString))
      output.putStrLn result.compress
      output.flush

end Bridge

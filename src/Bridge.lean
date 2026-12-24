/- A persistent worker that keeps elaborated programs. It finds typed sites in
declaration types and values, elaborates replies at a site, edits expressions in
place and writes checker exports. -/
module
import Lean
-- `Environment.setCheckedSync` and `Environment.base` are private. Only they
-- can drop local constants from an environment and keep the extension state
-- that elaboration needs.
import all Lean.Environment
import LeanExport.Basic

open Lean Elab Term Meta

namespace Bridge

def tag (key : String) (value : Json) := Json.mkObj [(key, value)]

/-- An elaborated source file or a mutant of one. -/
structure Program where
  /-- The environment after the source's imports. -/
  header : Environment
  env : Kernel.Environment
  /-- Local constants in declaration order. -/
  locals : Array Name
  /-- For each local constant, Lean's state at the start of its command: the
  kernel environment, as only there does Lean keep the state of extensions such as
  instances, notation and structures, and the scope, whose namespace and open
  declarations resolve names. -/
  starts : Std.HashMap Name (Kernel.Environment × Command.Scope)

def Program.start (p : Program) (name : Name) : IO (Kernel.Environment × Command.Scope) := do
  let some start := p.starts[name]? | throw (IO.userError s!"no start for {name}")
  return start

/-- The environment at the start of `name`, together with `visible`: the
imports, the local constants before `name` and the extension state at the start
of its command. Also returns the scope of that command. -/
def Program.scope (p : Program) (name : Name) (visible : List ConstantInfo := []) :
    IO (Environment × Command.Scope) := do
  let (start, scope) ← p.start name
  let mut constants := p.env.constants
  for n in p.locals[p.locals.findIdx (· == name):] do
    constants := {constants with map₂ := constants.map₂.erase n}
  for c in visible do
    constants := constants.insert c.name c
  return (p.header.setCheckedSync {start with constants}, scope)

/-- The inductive types declared together with `info`, if it is an inductive
type or a constructor. -/
def Program.block? (p : Program) : ConstantInfo → Option (List Name)
  | .inductInfo v => some v.all
  | .ctorInfo c => match p.env.find? c.induct with
    | some (.inductInfo v) => some v.all
    | _ => none
  | _ => none

/-- The local constant at which the scope of an edit to `info` ends. The kernel
checks an inductive block as a unit, before any of its constants. -/
def Program.boundary (p : Program) (info : ConstantInfo) : Name :=
  match p.block? info with
  | some all => (p.locals.find? (all.contains ·)).getD info.name
  | none => info.name

/-- The environment and scope in which an edit to `info` is elaborated. A
constructor also sees the inductive types of its block, as the kernel checks it. -/
def Program.siteScope (p : Program) (info : ConstantInfo) : IO (Environment × Command.Scope) :=
  let types := match info, p.block? info with
    | .ctorInfo _, some all => all.filterMap p.env.find?
    | _, _ => []
  p.scope (p.boundary info) types

/-- Whether the export starts from the local constant `info`: it is neither unsafe
nor partial, which con-leche and con-ron decline, and its name without any private
prefix is not internal. Lean generates internal declarations for its own use, such
as `_sunfold` and macro rules, which can use much of the `Lean` library; the export
holds them only if a root uses them. -/
def root (info : ConstantInfo) : Bool :=
  !info.isUnsafe && !info.isPartial && !(privateToUserName info.name).isInternal

/-- Exports the local roots with their dependencies. -/
def Program.export (p : Program) : IO Unit :=
  let roots := p.locals.filter fun n => (p.env.find? n).any root
  IO.FS.withFile "input.ndjson" .write fun h =>
    IO.withStdout (.ofHandle h)
      (LeanExport.dumpEnv (Environment.ofKernelEnv p.env) (some roots.toList))

structure Source where
  name : String
  text : String
  deriving FromJson

-- Cache only the state before the first command. Even files with the same
-- declarations must elaborate independently, with their own import headers.
abbrev Headers := IO.Ref (Std.HashMap (Array Import) Environment)

def checkMessages (messages : MessageLog) : IO Unit := do
  if messages.hasErrors then
    let errors ← (messages.toList.filter (·.severity == .error)).mapM (·.toString)
    throw (IO.userError (String.intercalate "\n" errors))

/-- The state after `snap`'s command and after each later one. -/
partial def afterCommands (snap : Language.Lean.CommandParsedSnapshot)
    (states : Array Command.State) : Array Command.State :=
  let states := states.push snap.elabSnap.resultSnap.get.cmdState
  match snap.nextCmdSnap? with
  | some next => afterCommands next.get states
  | none => states

/-- `states` holds the state before each command, then the final one. Each
constant starts at the last of them whose environment holds neither it nor a
later constant, so its extension state concerns only constants it can see. -/
def commandStarts (states : Array Command.State) (locals : Array Name) :
    Std.HashMap Name (Kernel.Environment × Command.Scope) := Id.run do
  let mut starts := {}
  let mut i := locals.size
  for state in states.reverse do
    while 0 < i do
      let n := locals[i - 1]!
      if state.env.contains n then break
      starts := starts.insert n (state.env.base.private, state.scopes.head!)
      i := i - 1
  return starts

def load (headers : Headers) (src : Source) : IO Program := do
  let ctx := Parser.mkInputContext src.text (src.name ++ ".lean")
  let (header, parser, messages) ← Parser.parseHeader ctx
  checkMessages messages
  let imports := HeaderSyntax.imports header
  let opts := ({} : Options).setBool `Elab.async false
  let base ← match (← headers.get)[imports]? with
    | some env => pure env
    | none => do
      -- Lean resets this flag after each import. All headers load serially.
      unsafe enableInitializersExecution
      -- A file that starts with `module` would import theorems without their proofs.
      let (env, msgs) ← processHeaderCore 0 imports (isModule := false) opts messages ctx
        (mainModule := `Seed)
      checkMessages msgs
      headers.modify (·.insert imports env)
      pure env
  let initial := Command.mkState base {} opts
  let state ← IO.processCommandsIncrementally ctx parser initial none
  checkMessages state.commandState.messages
  let env := state.commandState.env
  let locals := (← env.getLocalConstantInfos).map (·.name)
  unless locals.any (fun n => (env.find? n).any root) do
    throw (IO.userError "no exportable declarations")
  let starts := commandStarts (afterCommands state.initialSnap #[initial]) locals
  return {header := base, env := env.toKernelEnv, locals, starts}

/-- Declarations whose type or value an edit replaces. The kernel generates
recursors, so an edit to an inductive type or a constructor regenerates them. -/
def editable : ConstantInfo → Bool
  | .defnInfo _ | .thmInfo _ | .opaqueInfo _ | .axiomInfo _ | .inductInfo _ | .ctorInfo _ => true
  | .quotInfo _ | .recInfo _ => false

/-- The local constant `name`, if it is a mutation target: an editable root. -/
def Program.target? (p : Program) (name : Name) : Option ConstantInfo := do
  guard (p.env.constants.map₂.contains name)
  let info ← p.env.find? name
  guard (root info && editable info)
  return info

inductive Root where
  | type | value
  deriving BEq, FromJson, ToJson

inductive Step where
  | function | argument | lamType | lamBody | forallType | forallBody
  | letType | letValue | letBody | projStruct | mdataExpr
  deriving BEq, FromJson, ToJson

/-- A path from a declaration's type or value to one subterm under `depth` binders. -/
structure Site where
  declaration : Name
  root : Root
  path : Array Step
  depth : Nat
  deriving FromJson, ToJson

/-- A site whose original reads back unchanged, with what each arm shows of it. -/
structure Prepared where
  site : Site
  original : String
  universes : List Name
  locals : Array Name
  context : String
  deriving ToJson

structure Branch where
  step : Step
  expr : Expr
  replace : Expr → Expr
  binder : Option (Expr × BinderInfo × Option (Expr × Bool)) := none
  expected : Option Expr := none

-- A branch supplies both the traversal and its inverse. The inverse always
-- starts from the original node, so shared occurrences outside this path stay intact.
def branches (e : Expr) : Array Branch :=
  match e with
  | .app f a =>
    #[⟨.function, f, (e.updateApp! · a), none, none⟩,
      ⟨.argument, a, e.updateApp! f, none, none⟩]
  | .lam _ t b bi =>
    #[⟨.lamType, t, (e.updateLambdaE! · b), none, none⟩,
      ⟨.lamBody, b, e.updateLambdaE! t, some (t, bi, none), none⟩]
  | .forallE _ t b bi =>
    #[⟨.forallType, t, (e.updateForallE! · b), none, none⟩,
      ⟨.forallBody, b, e.updateForallE! t, some (t, bi, none), none⟩]
  | .letE _ t v b nd =>
    #[⟨.letType, t, (e.updateLetE! · v b), none, none⟩,
      ⟨.letValue, v, (e.updateLetE! t · b), none, some t⟩,
      ⟨.letBody, b, e.updateLetE! t v, some (t, .default, some (v, nd)), none⟩]
  | .proj _ _ s => #[⟨.projStruct, s, e.updateProj!, none, none⟩]
  | .mdata _ b => #[⟨.mdataExpr, b, e.updateMData!, none, none⟩]
  | _ => #[]

/-- Enters the branch's binder, if any, as a local named `x<i>` that no
constant, local or universe in scope already uses. -/
def Branch.enter (b : Branch) (xs : Array Expr) (k : Array Expr → TermElabM α) :
    TermElabM α := do
  let some (ty, bi, val) := b.binder | return ← k xs
  let mut i := xs.size + 1
  let mut n := Name.mkSimple s!"x{i}"
  while (← getEnv).contains n || ((← getLCtx).findFromUserName? n).isSome ||
      (← getLevelNames).contains n do
    i := i + 1
    n := Name.mkSimple s!"x{i}"
  let t := ty.instantiateRev xs
  if let some (v, nd) := val then
    withLetDecl n t (v.instantiateRev xs) (k ∘ xs.push) (nondep := nd)
  else
    withLocalDecl n bi t (k ∘ xs.push)

def binderText (n : Name) (bi : BinderInfo) (ty : String) : String :=
  let (l, r) := match bi with
    | .default => ("(", ")")
    | .implicit => ("{", "}")
    | .strictImplicit => ("⦃", "⦄")
    | .instImplicit => ("[", "]")
  s!" {l}{n} : {ty}{r}"

def universes (ps : List Name) (indent := "") : String :=
  if ps.isEmpty then "" else indent ++ "universe " ++ String.intercalate " " (ps.map toString) ++ "\n"

/-- Byte limits of prompt fields: a term, an expected type, and a binder or
dependency type. -/
def termBytes : Nat := 1200
def expectedBytes : Nat := 600
def contextBytes : Nat := 400
/-- The most constants whose signatures `typed` shows. -/
def maxSignatures : Nat := 12
/-- Bounds on the walk of one type or value: the subterms it visits, the eligible
sites it keeps, the length of a site's path and the binders in scope. -/
def maxVisits : Nat := 2048
def maxEligible : Nat := 128
def maxPath : Nat := 256
def maxBinders : Nat := 64

/-- Prints `e` with every detail except private prefixes. With them, a private
name does not read back as one identifier. -/
def printExpr (e : Expr) (limit : Nat) : TermElabM String :=
  withOptions (fun o => (o.setBool `pp.all true).setBool `pp.privateNames false) do
    let t ← withReducible (PrettyPrinter.delab e)
    let s := (← PrettyPrinter.ppTerm t).pretty 1000000
    if s.utf8ByteSize > limit then throwError "field too long"
    return s

inductive Refusal where
  | invalid (message : String)
  | outOfScope (message : String)
  | unchanged

def Refusal.json : Refusal → Json
  | .invalid msg => tag "invalid" (toJson msg)
  | .outOfScope msg => tag "out_of_scope" (toJson msg)
  | .unchanged => tag "unchanged" Json.null

/-- Lean tags the errors for unknown identifiers and constants. -/
def classify (msg : MessageData) : TermElabM Refusal := do
  let text := (← (← addMessageContext msg).toString).take 300 |>.toString
  return if msg.hasTag (· == unknownIdentifierMessageTag) then .outOfScope text else .invalid text

/-- Elaborates `src` under the locals `xs` with no expected type: the checkers
decide whether it fits the site. Lean binds an undeclared universe name as it
would an auto-bound one, but no undeclared local, so the scope check below
refuses both. Exceeding a limit makes the term invalid. -/
def readTerm (xs : Array Expr) (src : String) : TermElabM (Except Refusal Expr) := do
  let .ok stx := Parser.runParserCategory (← getEnv) `term src
    | return .error (.invalid "expected one Lean term")
  let params ← getLevelNames
  let elaborate : TermElabM (Except Refusal Expr) := withReader (fun ctx => {ctx with
      autoBoundImplicitContext := some {autoImplicitEnabled := true}
      autoBoundImplicitForbidden := fun _ => true}) do
    let e ← instantiateMVars (← elabTermAndSynthesize stx none)
    if let some msg := (← Core.getMessageLog).toList.find? (·.severity == .error) then
      return .error (← classify msg.data)
    return .ok e
  let e ← match ← tryCatchRuntimeEx elaborate (fun ex => .error <$> classify ex.toMessageData) with
    | .ok e => pure e
    | .error refusal => return .error refusal
  if e.hasSorry || e.hasMVar || e.hasLooseBVars then
    return .error (.invalid "incomplete term")
  let closed := e.abstract xs
  if closed.hasFVar || (collectLevelParams {} closed).params.any (!params.contains ·) then
    return .error (.outOfScope "free variable or universe outside the site")
  let env ← getEnv
  if closed.getUsedConstants.any (fun n => (env.find? n).all (·.isUnsafe)) then
    return .error (.outOfScope "constant unavailable to a safe declaration")
  return .ok closed

partial def stripMetadata (e : Expr) : Expr :=
  e.replace fun
    | .mdata _ b => some (stripMetadata b)
    | _ => none

/-- Equal up to binder names, binder annotations and metadata. -/
def same (a b : Expr) : Bool :=
  (stripMetadata a).eqv (stripMetadata b)

/-- The signatures of the first `maxSignatures` constants that `es` use, in order of
use. -/
def signatures (es : Array Expr) : TermElabM String := do
  let mut seen : NameSet := {}
  let mut out := ""
  for n in es.flatMap (·.getUsedConstants) do
    if seen.size == maxSignatures || seen.contains n then continue
    seen := seen.insert n
    let some info := (← getEnv).find? n | continue
    let some ty ← observing? (withLCtx {} #[] (printExpr info.type contextBytes)) | continue
    let ps := info.levelParams
    let levels := if ps.isEmpty then "" else ".{" ++ String.intercalate ", " (ps.map toString) ++ "}"
    -- As `printExpr` would print the constant.
    let name ← unresolveNameGlobal n (fullNames := true)
    out := out ++ "section\n" ++ universes ps "  " ++ s!"  #check (@{name}{levels} : {ty})\nend\n\n"
  return out

def prepare (site : Site) (xs : Array Expr) (e expected : Expr) : TermElabM Prepared := do
  let raw ← printExpr (e.instantiateRev xs) termBytes
  let original := if e.isLambda then "@(" ++ raw ++ ")" else raw
  let .ok recovered ← readTerm xs original | throwError "term failed to round trip"
  unless same recovered e do throwError "round trip changed expression"
  let ps ← getLevelNames
  let mut binders := ""
  let mut names := #[]
  for x in xs do
    let decl ← x.fvarId!.getDecl
    names := names.push decl.userName
    binders := binders ++ binderText decl.userName decl.binderInfo (← printExpr decl.type contextBytes)
  let context ← signatures #[e, expected]
  let declarations := universes ps ++ (if binders.isEmpty then "" else "variable" ++ binders ++ "\n")
  let ty ← printExpr expected expectedBytes
  let context := context ++ declarations ++ "\n-- Expected type of the replacement\n#check (" ++ ty ++ ")\n\n"
  return {site, original, universes := ps, locals := names, context}

/-- `x` with its own heartbeat budget, or `none` with the state restored if it
fails or exceeds a limit. -/
def bounded (x : TermElabM α) : TermElabM (Option α) := do
  let s ← saveState
  withCurrHeartbeats <| tryCatchRuntimeEx (some <$> x) fun _ => do
    s.restore
    return none

structure Walk where
  visits : Nat := 0
  sites : Nat := 0
  eligible : Array Prepared := #[]

/-- Visits the subterms of a root in preorder. A subterm whose type is known is a
site, and it is eligible if its original reads back unchanged. -/
partial def walk (site : Site) (xs : Array Expr) (e : Expr) (expected : Option Expr)
    (stats : Walk) : TermElabM Walk := do
  if stats.visits >= maxVisits || stats.eligible.size >= maxEligible ||
      site.path.size >= maxPath || xs.size > maxBinders then
    return stats
  let mut stats := {stats with visits := stats.visits + 1}
  -- Metadata describes the source location or annotation, not a separate term.
  unless e.isMData do
    let ty ← match expected with
      | some t => pure (some t)
      | none => bounded (inferType (e.instantiateRev xs))
    if let some t := ty then
      stats := {stats with sites := stats.sites + 1}
      if let some prepared ← bounded (withoutModifyingState (prepare site xs e t)) then
        stats := {stats with eligible := stats.eligible.push prepared}
  for b in branches e do
    let ty ← if b.step == .argument then
      bounded do
        let .forallE _ domain _ _ ← whnf (← inferType (e.appFn!.instantiateRev xs))
          | throwError "expected a function type"
        pure domain
      else pure (b.expected.map (·.instantiateRev xs))
    stats ← b.enter xs fun ys =>
      walk {site with path := site.path.push b.step, depth := ys.size} ys b.expr ty stats
  return stats

/-- Runs `task` in `env`, where names resolve in the namespace and open declarations
of `scope`. -/
def runTerm (env : Environment) (scope : Command.Scope) (name : Name) (params : List Name)
    (task : TermElabM α) : IO (α × Environment) := do
  let opts := (({} : Options).setBool `autoImplicit false).setBool `Elab.async false
    |>.setBool `checkBinderAnnotations false |>.set `maxRecDepth (1024 : Nat)
  let (result, state, _, _) ← (withoutErrToSorry <| withoutAutoBoundImplicit <|
    withDeclName name <| withLevelNames params task).toIO
    {fileName := "<replacement>", fileMap := default, options := opts,
     currNamespace := scope.currNamespace, openDecls := scope.openDecls} {env} {} {} {} {}
  return (result, state.env)

/-- The expression at `root` of `info`, if it has one, and how to replace it. A
constructor states how many fields its type has. -/
def rootOf? : ConstantInfo → Root → Option (Expr × (Expr → ConstantInfo))
  | .defnInfo d, .type => some (d.type, fun e => .defnInfo {d with type := e})
  | .defnInfo d, .value => some (d.value, fun e => .defnInfo {d with value := e})
  | .thmInfo d, .type => some (d.type, fun e => .thmInfo {d with type := e})
  | .thmInfo d, .value => some (d.value, fun e => .thmInfo {d with value := e})
  | .opaqueInfo d, .type => some (d.type, fun e => .opaqueInfo {d with type := e})
  | .opaqueInfo d, .value => some (d.value, fun e => .opaqueInfo {d with value := e})
  | .axiomInfo d, .type => some (d.type, fun e => .axiomInfo {d with type := e})
  | .inductInfo d, .type => some (d.type, fun e => .inductInfo {d with type := e})
  | .ctorInfo d, .type => some (d.type, fun e =>
      .ctorInfo {d with type := e, numFields := e.getNumHeadForalls - d.numParams})
  | _, _ => none

def inspect (p : Program) : IO Json := do
  let mut groups := #[]
  let mut targets := 0
  let mut sites := 0
  for n in p.locals do
    let some info := p.target? n | continue
    let (env, scope) ← p.siteScope info
    let walkRoot (root : Root) (expected : Option Expr) : IO Walk := do
      let some (e, _) := rootOf? info root | return {}
      let task := walk {declaration := n, root, path := #[], depth := 0} #[] e expected {}
      return (← runTerm env scope n info.levelParams task).1
    let typeSites ← walkRoot .type none
    let valueSites ← walkRoot .value (some info.type)
    let eligible := typeSites.eligible ++ valueSites.eligible
    if !eligible.isEmpty then groups := groups.push eligible
    targets := targets + 1
    sites := sites + typeSites.sites + valueSites.sites
  return tag "sites" (Json.mkObj [
    ("targets", toJson targets), ("sites", toJson sites), ("eligible", toJson groups)])

partial def replace (site : Site) (src : String) (e : Expr) (xs : Array Expr := #[])
    (i : Nat := 0) : TermElabM (Except Refusal Expr) := do
  if let some step := site.path[i]? then
    let some b := (branches e).find? (·.step == step) | throwError "invalid site path"
    return ← b.enter xs fun ys => (·.map b.replace) <$> replace site src b.expr ys (i+1)
  if xs.size != site.depth then throwError "invalid site depth"
  match ← readTerm xs src with
  | .ok r => return if same e r then .error .unchanged else .ok r
  | .error error => return .error error

/-- The local recursors of the inductive block `all`, by name. -/
def recursors (env : Kernel.Environment) (all : List Name) : Array Name :=
  let names := env.constants.map₂.foldl (init := #[]) fun names n c =>
    match c with
    | .recInfo r => if r.all == all then names.push n else names
    | _ => names
  names.qsort Name.lt

/-- The inductive block `all` as its export declares it, so without metadata, and
its first type. -/
def block (env : Kernel.Environment) (all : List Name) :
    IO (InductiveVal × List InductiveType) := do
  let find (n : Name) : IO ConstantInfo := do
    let some c := env.find? n | throw (IO.userError s!"missing {n}")
    return c
  let vals ← all.mapM fun t => do
    let .inductInfo v ← find t | throw (IO.userError s!"{t} is not an inductive type")
    return v
  let first :: _ := vals | throw (IO.userError "empty inductive block")
  let types ← vals.mapM fun v => do
    let ctors ← v.ctors.mapM fun c => return {name := c, type := stripMetadata (← find c).type}
    return {name := v.name, type := stripMetadata v.type, ctors, isImpredicative := v.isImpredicative
            isK := v.isK, hasProjections := v.hasProjections, hasEta := v.hasEta
            hasLargeElim := v.hasLargeElim}
  return (first, types)

/-- `types` with the flags that the `inductive` command gives them. They claim
features, such as structure eta, that the kernel checks each type may have. -/
def inferFlags (numParams : Nat) (types : List InductiveType) :
    TermElabM (List InductiveType) :=
  withLocalDeclsD (types.toArray.map fun t => (t.name, fun _ => pure t.type)) fun block => do
    -- Lean infers flags while the types of the block are still local variables.
    let abstracted (e : Expr) := e.replace fun
      | .const n _ => (types.findIdx? (·.name == n)).map (block[·]!)
      | _ => none
    let plain := types.map fun t => {
      name := t.name, type := t.type
      ctors := t.ctors.map fun c => {c with type := abstracted c.type}
      isImpredicative := false, isK := false, hasProjections := false, hasEta := false
      hasLargeElim := false}
    let flagged ← Command.inferInductiveFlags numParams block plain
    return flagged.zipWith (fun f t => {f with ctors := t.ctors}) types

def setFlags (env : Kernel.Environment) (t : InductiveType) : Kernel.Environment :=
  match env.find? t.name with
  | some (.inductInfo v) => env.add <| .inductInfo {v with
      isImpredicative := t.isImpredicative, isK := t.isK, hasProjections := t.hasProjections
      hasEta := t.hasEta, hasLargeElim := t.hasLargeElim}
  | _ => env

/-- `p` with the recursors that the kernel generates for the block `all`, as
`Lean.Replay` does when it checks the export, or `none` if the kernel rejects the
block. -/
def Program.regenerate (p : Program) (all : List Name) : IO (Option Program) := do
  let (first, types) ← block p.env all
  let old := recursors p.env all
  let members := all ++ types.flatMap (·.ctors.map (·.name)) ++ old.toList
  let cleared := members.foldl (init := p.env) fun e n =>
    {e with constants := {e.constants with map₂ := e.constants.map₂.erase n}}
  let decl := Declaration.inductDecl first.levelParams first.numParams types first.isUnsafe
  let .ok env := cleared.addDeclCore 0 0 decl none | return none
  let new := recursors env all
  -- A recursor that the block no longer has stays only for the constants that use it.
  let used (r : Name) := p.locals.any fun n =>
    !members.contains n && (env.find? n).any (·.getUsedConstantsAsSet.contains r)
  let kept := (old.filter fun r => !new.contains r && used r).filterMap p.env.find?
  -- New recursors follow the rest of the block.
  let fresh := new.filter (!old.contains ·)
  let after := p.locals.size - p.locals.reverse.findIdx members.contains
  let start ← p.start first.name
  return some {p with
    env := kept.foldl Kernel.Environment.add env
    locals := p.locals[:after].toArray ++ fresh ++ p.locals[after:].toArray
    starts := fresh.foldl (·.insert · start) p.starts}

structure Edit where
  parent : String
  site : Site
  reply : String
  deriving FromJson

def edit (p : Program) (change : Edit) : IO (Except Refusal Program) := do
  let n := change.site.declaration
  let some info := p.target? n | throw (IO.userError "missing target")
  let some (root, setRoot) := rootOf? info change.site.root | throw (IO.userError "missing root")
  let block? := p.block? info
  let (siteEnv, scope) ← p.siteScope info
  let (result, replyEnv) ← runTerm siteEnv scope n info.levelParams
    (replace change.site change.reply root)
  let .ok replacement := result | return result.map fun _ => p
  -- Elaborating a term can generate helper declarations, e.g. matchers.
  -- Insert them where the scope ends and retain the original declaration order.
  let mut env := p.env
  let mut added := #[]
  for aux in ← replyEnv.getLocalConstantInfos do
    let some declaration := replyEnv.find? aux.name | continue
    if (siteEnv.find? aux.name).isSome then continue
    if (env.find? aux.name).isSome then return .error (.outOfScope "auxiliary declaration name collision")
    if declaration.isUnsafe || declaration.type.hasSorry ||
        (declaration.value? (allowOpaque := true)).any Expr.hasSorry then
      return .error (.invalid "incomplete or unsafe auxiliary declaration")
    -- An auxiliary axiom, such as the one that `native_decide` adds, states the
    -- reply's claim without a proof for the kernel to check.
    if declaration matches .axiomInfo _ then return .error (.invalid "auxiliary axiom")
    if block?.any (·.any declaration.getUsedConstantsAsSet.contains) then
      return .error (.outOfScope "auxiliary declaration uses its own inductive block")
    env := env.add declaration
    added := added.push aux.name
  let index := p.locals.findIdx (· == p.boundary info)
  let locals := p.locals[:index].toArray ++ added ++ p.locals[index:].toArray
  let start ← p.start n
  let starts := added.foldl (·.insert · start) p.starts
  env := env.add (setRoot replacement)
  -- The flags of an ordinary `inductive` command follow the edit. Flags that the
  -- source states itself, with `Lean.addDecl`, stay, and so do those of a block that
  -- is too broken to infer them for.
  if let some all := block? then
    let flagged? (env : Kernel.Environment) : IO (Option (List InductiveType)) := do
      let (first, types) ← block env all
      try some <$> Prod.fst <$> runTerm siteEnv scope n info.levelParams (inferFlags first.numParams types)
      catch _ => return none
    if (← flagged? p.env) == some (← block p.env all).2 then
      env := ((← flagged? env).getD []).foldl setFlags env
  -- A block's recursors can depend on everything before it, for example on a type
  -- through which it nests. The checkers stop at the first block that the kernel
  -- rejects, and the kernel need not terminate on a block that nests through it.
  let mut program := {p with env, locals, starts}
  for m in locals[index:] do
    if let some (.inductInfo v) := env.find? m then
      if v.all.head? == some m then
        let some next ← program.regenerate v.all | break
        program := next
  return .ok program

structure State where
  current : Option Program := none
  retained : Std.HashMap String Program := {}

def dispatch (headers : Headers) (state : IO.Ref State) (msg : Json) : IO Json := do
  if let .ok src := msg.getObjValAs? Source "source" then
    let program ← load headers src
    program.export
    state.modify fun s => {s with current := some program}
    return tag "exported" Json.null
  if let .ok change := msg.getObjValAs? Edit "edit" then
    let some p := (← state.get).retained[change.parent]? | throw (IO.userError "missing parent")
    match ← edit p change with
    | .error refused => return refused.json
    | .ok program =>
      program.export
      state.modify fun s => {s with current := some program}
      return tag "exported" Json.null
  let some p := (← state.get).current | throw (IO.userError "no current export")
  if let .ok _ := msg.getObjVal? "inspect" then
    return ← inspect p
  let name ← IO.ofExcept (msg.getObjValAs? String "remember")
  state.modify fun s => {s with retained := s.retained.insert name p}
  return tag "remembered" Json.null

public def run : IO Unit := do
  initSearchPath (← findSysroot)
  let headers ← IO.mkRef {}
  let state ← IO.mkRef {}
  let input ← IO.getStdin
  let output ← IO.getStdout
  -- Seed commands and term elaborators share neither the protocol input nor output.
  let empty ← IO.mkRef { : IO.FS.Stream.Buffer }
  IO.withStdin (.ofBuffer empty) <| IO.withStdout (← IO.getStderr) do
    repeat
      let line ← input.getLine
      if line.isEmpty then break
      let result ← try dispatch headers state (← IO.ofExcept (Json.parse line))
                   catch e => pure (tag "error" (toJson e.toString))
      output.putStrLn result.compress
      output.flush

end Bridge

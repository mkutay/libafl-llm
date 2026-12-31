/- Finds the sites of a program and writes what each arm shows of them. -/
module
public import Worker.Program
public import Worker.Site
public import Worker.Term

public section

open Lean Elab Term Meta

namespace Worker

/-- A site whose original reads back unchanged, with what each arm shows of it. -/
structure Prepared where
  site : Site
  kind : SiteKind
  original : String
  universes : List Name
  locals : Array Name
  context : String
  deriving ToJson

def binderText (n : Name) (bi : BinderInfo) (ty : String) : String :=
  let (l, r) := match bi with
    | .default => ("(", ")")
    | .implicit => ("{", "}")
    | .strictImplicit => ("\u2983", "\u2984")
    | .instImplicit => ("[", "]")
  s!" {l}{n} : {ty}{r}"

def universes (ps : List Name) : String :=
  if ps.isEmpty then "" else "universe " ++ String.intercalate " " (ps.map toString) ++ "\n"

/-- Byte limits of prompt fields: a term, an expected type, a binder type and a universe level. -/
def termBytes : Nat := 1200
def expectedBytes : Nat := 600
def binderBytes : Nat := 400
def levelBytes : Nat := 200
/-- Bounds on the walk of one type or value: the subterms it visits, the eligible
sites it keeps, the length of a site's path and the binders in scope. -/
def maxVisits : Nat := 2048
def maxEligible : Nat := 128
def maxPath : Nat := 256
def maxBinders : Nat := 64

/-- `x` with its own heartbeat budget, or `none` with the state restored if it
fails or exceeds a limit. -/
def bounded (x : TermElabM alpha) : TermElabM (Option alpha) := do
  let s <- saveState
  withCurrHeartbeats <| tryCatchRuntimeEx (some <$> x) fun _ => do
    s.restore
    return none

def scopeDeclarations (xs : Array Expr) :
    TermElabM (Prod (List Name) (Prod (Array Name) String)) := do
  let ps <- getLevelNames
  let mut binders := ""
  let mut names := #[]
  for x in xs do
    let decl <- x.fvarId!.getDecl
    names := names.push decl.userName
    binders := binders ++ binderText decl.userName decl.binderInfo (<- printExpr decl.type binderBytes)
  let declarations := universes ps ++ (if binders.isEmpty then "" else "variable" ++ binders ++ "\n")
  return (ps, names, declarations)

/-- A site whose original reads back unchanged, with the declarations in scope, then a
comment heading and the `#check` line that `check` prints. -/
def finishPreparation (site : Site) (kind : SiteKind) (xs : Array Expr) (original heading : String)
    (check : TermElabM String) : TermElabM Prepared := do
  let (ps, names, declarations) <- scopeDeclarations xs
  let context := declarations ++ "\n-- " ++ heading ++ "\n#check " ++ (<- check) ++ "\n\n"
  return {site, kind, original, universes := ps, locals := names, context}

def prepare (site : Site) (xs : Array Expr) (e expected : Expr) : TermElabM Prepared := do
  let raw <- printExpr (e.instantiateRev xs) termBytes
  let original := if e.isLambda then "@(" ++ raw ++ ")" else raw
  let .ok recovered <- readTerm xs original | throwError "term failed to round trip"
  unless same recovered e do throwError "round trip changed expression"
  finishPreparation site .term xs original "Expected type of the replacement" do
    return "(" ++ (<- printExpr expected expectedBytes) ++ ")"

def prepareLevel (site : Site) (xs : Array Expr) (host : Expr) (hostType : Option Expr)
    (l : Level) : TermElabM Prepared := do
  let original <- printLevel l levelBytes
  let .ok recovered <- readLevel original | throwError "level failed to round trip"
  unless recovered == l do throwError "round trip changed level"
  finishPreparation site .level xs original "Term whose universe level is being replaced" do
    let hostText <- printExpr (host.instantiateRev xs) termBytes
    let ty? <- match hostType with
      | some t => bounded (printExpr t expectedBytes)
      | none => pure none
    return match ty? with
      | some ty => "(" ++ hostText ++ " : " ++ ty ++ ")"
      | none => "(" ++ hostText ++ ")"

structure CandidateWalk where
  visits : Nat := 0
  candidates : Array (TermElabM (Option Prepared)) := #[]

def capture (task : TermElabM Prepared) : TermElabM (TermElabM (Option Prepared)) := do
  let tctx <- readThe Term.Context
  let mctx <- readThe Meta.Context
  return withTheReader Term.Context (fun _ => tctx) <|
    withTheReader Meta.Context (fun _ => mctx) <|
      bounded (withoutModifyingState task)

partial def walkLevel (site : Site) (xs : Array Expr) (host : Expr) (hostType : Option Expr)
    (l : Level) (stats : CandidateWalk) : TermElabM CandidateWalk := do
  if stats.visits >= maxVisits || site.path.size >= maxPath then
    return stats
  let task <- capture (prepareLevel site xs host hostType l)
  let mut stats := {visits := stats.visits + 1, candidates := stats.candidates.push task}
  for b in levelBranches l do
    stats <- walkLevel {site with path := site.path.push b.step} xs host hostType b.level stats
  return stats

/-- Visits the subterms and universe levels of a root in preorder, up to `maxVisits`,
collecting every candidate site so selection spans the whole declaration. -/
partial def walkCandidates (site : Site) (xs : Array Expr) (e : Expr) (expected : Option Expr)
    (stats : CandidateWalk) : TermElabM CandidateWalk := do
  if stats.visits >= maxVisits || site.path.size >= maxPath || xs.size > maxBinders then
    return stats
  let mut stats := {stats with visits := stats.visits + 1}
  -- Metadata describes the source location or annotation, not a separate term.
  unless e.isMData do
    let ty <- match expected with
      | some t => pure (some t)
      | none => bounded (inferType (e.instantiateRev xs))
    if let some t := ty then
      let task <- capture (prepare site xs e t)
      stats := {stats with candidates := stats.candidates.push task}
    for b in exprLevels e do
      stats <- walkLevel {site with path := site.path.push b.step, depth := xs.size} xs e ty b.level stats
  for b in branches e do
    let ty <- if b.step == .argument then
      bounded do
        let .forallE _ domain _ _ <- whnf (<- inferType (e.appFn!.instantiateRev xs))
          | throwError "expected a function type"
        pure domain
      else pure (b.expected.map (fun t => t.instantiateRev xs))
    stats <- b.enter xs fun ys =>
      walkCandidates {site with path := site.path.push b.step, depth := ys.size} ys b.expr ty stats
  return stats

/-- Prepares up to `limit` eligible sites from evenly spaced buckets across
`candidates`, preserving their preorder. -/
def selectEligible (candidates : Array (TermElabM (Option Prepared)))
    (limit : Nat := maxEligible) : TermElabM (Array Prepared) := do
  let n := candidates.size
  let buckets := Nat.min limit n
  if buckets == 0 then return #[]
  let mut kept : Array (Prod Nat Prepared) := #[]
  let mut cursors : Array (Prod Nat Nat) := #[]
  for b in [0:buckets] do
    let start := b * n / buckets
    let stop := (b + 1) * n / buckets
    let mut j := start
    let mut found := false
    while j < stop && !found do
      if let some p <- candidates[j]! then
        kept := kept.push (j, p)
        found := true
      j := j + 1
    cursors := cursors.push (j, stop)
  let mut progress := true
  while kept.size < limit && progress do
    progress := false
    for b in [0:buckets] do
      if kept.size < limit then
        let (j, stop) := cursors[b]!
        if j < stop then
          progress := true
          cursors := cursors.set! b (j + 1, stop)
          if let some p <- candidates[j]! then
            kept := kept.push (j, p)
  return (kept.qsort (fun a b => a.1 < b.1)).map Prod.snd

structure Walk where
  sites : Nat := 0
  eligible : Array Prepared := #[]

def walk (site : Site) (xs : Array Expr) (e : Expr) (expected : Option Expr) :
    TermElabM Walk := do
  let collected <- walkCandidates site xs e expected {}
  let eligible <- selectEligible collected.candidates
  return {sites := collected.candidates.size, eligible}

/-- The targets of a program, the sites in them and the eligible ones, grouped by
target. -/
structure Sites where
  targets : Nat := 0
  sites : Nat := 0
  eligible : Array (Array Prepared) := #[]
  deriving ToJson

def Program.inspect (p : Program) : IO Sites := do
  let mut found := {}
  for n in p.locals do
    let some info := p.target? n | continue
    let (env, scope) <- p.siteScope info
    let walkRoot (root : Root) (expected : Option Expr) : IO Walk := do
      let some (e, _) := rootOf? info root | return {}
      let task := walk {declaration := n, root, path := #[], depth := 0} #[] e expected
      return (<- runTerm env scope n info.levelParams task).1
    let typeSites <- walkRoot .type none
    let valueSites <- walkRoot .value (some info.type)
    let eligible := typeSites.eligible ++ valueSites.eligible
    found := {
      targets := found.targets + 1
      sites := found.sites + typeSites.sites + valueSites.sites
      eligible := if eligible.isEmpty then found.eligible else found.eligible.push eligible}
  return found

end Worker

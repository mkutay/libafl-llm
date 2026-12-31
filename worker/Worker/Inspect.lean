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

def prepare (site : Site) (xs : Array Expr) (e expected : Expr) : TermElabM Prepared := do
  let raw <- printExpr (e.instantiateRev xs) termBytes
  let original := if e.isLambda then "@(" ++ raw ++ ")" else raw
  let .ok recovered <- readTerm xs original | throwError "term failed to round trip"
  unless same recovered e do throwError "round trip changed expression"
  let (ps, names, declarations) <- scopeDeclarations xs
  let ty <- printExpr expected expectedBytes
  let context := declarations ++ "\n-- Expected type of the replacement\n#check (" ++ ty ++ ")\n\n"
  return {site, original, universes := ps, locals := names, context}

def prepareLevel (site : Site) (xs : Array Expr) (host : Expr) (hostType : Option Expr)
    (l : Level) : TermElabM Prepared := do
  let original <- printLevel l levelBytes
  let .ok recovered <- readLevel original | throwError "level failed to round trip"
  unless recovered == l do throwError "round trip changed level"
  let (ps, names, declarations) <- scopeDeclarations xs
  let hostText <- printExpr (host.instantiateRev xs) termBytes
  let ty? <- match hostType with
    | some t => bounded (printExpr t expectedBytes)
    | none => pure none
  let check := match ty? with
    | some ty => "(" ++ hostText ++ " : " ++ ty ++ ")"
    | none => "(" ++ hostText ++ ")"
  let context := declarations ++
    "\n-- Term whose universe level is being replaced\n#check " ++ check ++ "\n\n"
  return {site, original, universes := ps, locals := names, context}

structure Walk where
  visits : Nat := 0
  sites : Nat := 0
  eligible : Array Prepared := #[]

partial def walkLevel (site : Site) (xs : Array Expr) (host : Expr) (hostType : Option Expr)
    (l : Level) (stats : Walk) : TermElabM Walk := do
  if stats.visits >= maxVisits || stats.eligible.size >= maxEligible ||
      site.path.size >= maxPath then
    return stats
  let mut stats := {stats with visits := stats.visits + 1, sites := stats.sites + 1}
  if let some prepared <- bounded (withoutModifyingState (prepareLevel site xs host hostType l)) then
    stats := {stats with eligible := stats.eligible.push prepared}
  for b in levelBranches l do
    stats <- walkLevel {site with path := site.path.push b.step} xs host hostType b.level stats
  return stats

/-- Visits the subterms and universe levels of a root in preorder. A subterm whose
type is known, or a universe level in a sort or constant, is a site, and it is
eligible if its original reads back unchanged. -/
partial def walk (site : Site) (xs : Array Expr) (e : Expr) (expected : Option Expr)
    (stats : Walk) : TermElabM Walk := do
  if stats.visits >= maxVisits || stats.eligible.size >= maxEligible ||
      site.path.size >= maxPath || xs.size > maxBinders then
    return stats
  let mut stats := {stats with visits := stats.visits + 1}
  -- Metadata describes the source location or annotation, not a separate term.
  unless e.isMData do
    let ty <- match expected with
      | some t => pure (some t)
      | none => bounded (inferType (e.instantiateRev xs))
    if let some t := ty then
      stats := {stats with sites := stats.sites + 1}
      if let some prepared <- bounded (withoutModifyingState (prepare site xs e t)) then
        stats := {stats with eligible := stats.eligible.push prepared}
    for (step, l, _) in exprLevels e do
      stats <- walkLevel {site with path := site.path.push step, depth := xs.size} xs e ty l stats
  for b in branches e do
    let ty <- if b.step == .argument then
      bounded do
        let .forallE _ domain _ _ <- whnf (<- inferType (e.appFn!.instantiateRev xs))
          | throwError "expected a function type"
        pure domain
      else pure (b.expected.map (fun t => t.instantiateRev xs))
    stats <- b.enter xs fun ys =>
      walk {site with path := site.path.push b.step, depth := ys.size} ys b.expr ty stats
  return stats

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
      let task := walk {declaration := n, root, path := #[], depth := 0} #[] e expected {}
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

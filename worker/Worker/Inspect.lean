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

/-- The signatures of the first `maxSignatures` constants that `es` use, in order of
use. -/
def signatures (es : Array Expr) : TermElabM String := do
  let mut seen : NameSet := {}
  let mut out := ""
  for n in es.flatMap Expr.getUsedConstants do
    if seen.size == maxSignatures || seen.contains n then continue
    seen := seen.insert n
    let some info := (<- getEnv).find? n | continue
    let some ty <- observing? (withLCtx {} #[] (printExpr info.type contextBytes)) | continue
    let ps := info.levelParams
    let levels := if ps.isEmpty then "" else ".{" ++ String.intercalate ", " (ps.map toString) ++ "}"
    -- As `printExpr` would print the constant.
    let name <- unresolveNameGlobal n (fullNames := true)
    out := out ++ "section\n" ++ universes ps "  " ++ s!"  #check (@{name}{levels} : {ty})\nend\n\n"
  return out

def prepare (site : Site) (xs : Array Expr) (e expected : Expr) : TermElabM Prepared := do
  let raw <- printExpr (e.instantiateRev xs) termBytes
  let original := if e.isLambda then "@(" ++ raw ++ ")" else raw
  let .ok recovered <- readTerm xs original | throwError "term failed to round trip"
  unless same recovered e do throwError "round trip changed expression"
  let ps <- getLevelNames
  let mut binders := ""
  let mut names := #[]
  for x in xs do
    let decl <- x.fvarId!.getDecl
    names := names.push decl.userName
    binders := binders ++ binderText decl.userName decl.binderInfo (<- printExpr decl.type contextBytes)
  let context <- signatures #[e, expected]
  let declarations := universes ps ++ (if binders.isEmpty then "" else "variable" ++ binders ++ "\n")
  let ty <- printExpr expected expectedBytes
  let context := context ++ declarations ++ "\n-- Expected type of the replacement\n#check (" ++ ty ++ ")\n\n"
  return {site, original, universes := ps, locals := names, context}

/-- `x` with its own heartbeat budget, or `none` with the state restored if it
fails or exceeds a limit. -/
def bounded (x : TermElabM alpha) : TermElabM (Option alpha) := do
  let s <- saveState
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
    let ty <- match expected with
      | some t => pure (some t)
      | none => bounded (inferType (e.instantiateRev xs))
    if let some t := ty then
      stats := {stats with sites := stats.sites + 1}
      if let some prepared <- bounded (withoutModifyingState (prepare site xs e t)) then
        stats := {stats with eligible := stats.eligible.push prepared}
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

/- Applies a reply to a program. -/
module
public import Worker.Inductive
public import Worker.Site

public section

open Lean Elab Term Meta

namespace Worker

/-- The local constants that an edit to `changed` can affect, in declaration order:
those constants and every constant that uses an affected one. The kernel checks an
inductive block as a unit, so a block with an affected member is affected whole,
recursors included, although they come before the constructors. -/
def Program.affected (p : Program) (changed : Array Name) : Array Name := Id.run do
  let mark (affected : NameSet) (info : ConstantInfo) : NameSet := Id.run do
    let mut affected := affected.insert info.name
    if let some all := p.block? info then
      affected := (recursors p.env all).foldl NameSet.insert affected
      for type in all do
        affected := affected.insert type
        if let some (.inductInfo v) := p.env.find? type then
          affected := v.ctors.foldl NameSet.insert affected
    return affected
  let mut affected := (changed.filterMap p.env.find?).foldl mark {}
  for n in p.locals do
    if affected.contains n then continue
    let some info := p.env.find? n | continue
    if info.getUsedConstantsAsSet.any affected.contains then
      affected := mark affected info
  return p.locals.filter affected.contains

/-- One reply for a site of a retained program. -/
structure Edit where
  parent : String
  site : Site
  reply : String
  deriving FromJson

/-- `l` with the universe level `src` in place of the sub-level at `site.path[i:]`. -/
partial def replaceLevel (site : Site) (src : String) (l : Level) (i : Nat) :
    TermElabM (Except Refusal Level) := do
  if let some step := site.path[i]? then
    let some b := (levelBranches l).find? (fun b => b.step == step)
      | throwError "invalid level site path"
    return (<- replaceLevel site src b.level (i + 1)).map b.replace
  match <- readLevel src with
  | .ok r => return if l == r then .error .unchanged else .ok r
  | .error error => return .error error

/-- `e` with the term or universe level `src` in place of the target at `site`. -/
partial def replace (site : Site) (src : String) (e : Expr) (xs : Array Expr := #[])
    (i : Nat := 0) : TermElabM (Except Refusal Expr) := do
  if let some step := site.path[i]? then
    if let some (_, l, setLevel) := (exprLevels e).find? (fun (s, _, _) => s == step) then
      if xs.size != site.depth then throwError "invalid site depth"
      return (<- replaceLevel site src l (i + 1)).map setLevel
    let some b := (branches e).find? (fun b => b.step == step) | throwError "invalid site path"
    return <- b.enter xs fun ys =>
      (fun result => result.map b.replace) <$> replace site src b.expr ys (i+1)
  if xs.size != site.depth then throwError "invalid site depth"
  match <- readTerm xs src with
  | .ok r => return if same e r then .error .unchanged else .ok r
  | .error error => return .error error

/-- The declarations that Lean generated while it elaborated a reply, such as
matchers: those in `after` but not in `before`. -/
def helpers (p : Program) (block : List Name) (before after : Environment) :
    IO (Except Refusal (Array ConstantInfo)) := do
  let mut found := #[]
  for {name, ..} in <- after.getLocalConstantInfos do
    let some helper := after.find? name | continue
    if (before.find? name).isSome then continue
    if (p.env.find? name).isSome then
      return .error (.outOfScope "auxiliary declaration name collision")
    if helper.isUnsafe || helper.type.hasSorry ||
        (helper.value? (allowOpaque := true)).any Expr.hasSorry then
      return .error (.invalid "incomplete or unsafe auxiliary declaration")
    -- An auxiliary axiom, such as the one that `native_decide` adds, states the
    -- reply's claim without a proof for the kernel to check.
    if helper matches .axiomInfo _ then return .error (.invalid "auxiliary axiom")
    if block.any helper.getUsedConstantsAsSet.contains then
      return .error (.outOfScope "auxiliary declaration uses its own inductive block")
    found := found.push helper
  return .ok found

/-- `p` with the reply in place of the site's subterm. Every declaration keeps its
place, and those that Lean generated for the reply go where the site's scope ends. -/
def Program.edit (p : Program) (change : Edit) : IO (Except Refusal Program) := do
  let n := change.site.declaration
  let some info := p.target? n | throw (IO.userError "missing target")
  let some (root, setRoot) := rootOf? info change.site.root | throw (IO.userError "missing root")
  let block? := p.block? info
  let (env, scope) <- p.siteScope info
  let (result, after) <- runTerm env scope n info.levelParams (replace change.site change.reply root)
  let replacement <- match result with
    | .ok e => pure e
    | .error refusal => return .error refusal
  let added <- match <- helpers p (block?.getD []) env after with
    | .ok added => pure added
    | .error refusal => return .error refusal
  let index := p.locals.findIdx (fun n => n == p.boundary info)
  let mut edited <- p.insert index added n
  edited := {edited with env := put edited.env (setRoot replacement)}
  if let some all := block? then
    edited <- edited.reflag p all fun task => return (<- runTerm env scope n info.levelParams task).1
  return .ok (<- edited.regenerateFrom (index + added.size))

end Worker

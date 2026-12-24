/- Keeps what the kernel generates for inductive types in step with an edit. -/
module
public import Worker.Program
public import Worker.Term

public section

open Lean Elab Term Meta

namespace Worker

/-- The local recursors of the inductive block `all`, by name. -/
def recursors (env : Kernel.Environment) (all : List Name) : Array Name :=
  let names := env.constants.foldStage2 (s := #[]) fun names n c =>
    match c with
    | .recInfo r => if r.all == all then names.push n else names
    | _ => names
  names.qsort Name.lt

/-- The inductive block `all` as its export declares it, so without metadata, and
its first type. -/
def block (env : Kernel.Environment) (all : List Name) :
    IO (Prod InductiveVal (List InductiveType)) := do
  let find (n : Name) : IO ConstantInfo := do
    let some c := env.find? n | throw (IO.userError s!"missing {n}")
    return c
  let vals <- all.mapM fun t => do
    let .inductInfo v <- find t | throw (IO.userError s!"{t} is not an inductive type")
    return v
  let first :: _ := vals | throw (IO.userError "empty inductive block")
  let types <- vals.mapM fun v => do
    let ctors <- v.ctors.mapM fun c => return {name := c, type := stripMetadata (<- find c).type}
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
      | .const n _ => (types.findIdx? (fun t => t.name == n)).map (fun i => block[i]!)
      | _ => none
    let plain := types.map fun t => {
      name := t.name, type := t.type
      ctors := t.ctors.map fun c => {c with type := abstracted c.type}
      isImpredicative := false, isK := false, hasProjections := false, hasEta := false
      hasLargeElim := false}
    let flagged <- Command.inferInductiveFlags numParams block plain
    return flagged.zipWith (fun f t => {f with ctors := t.ctors}) types

def setFlags (env : Kernel.Environment) (t : InductiveType) : Kernel.Environment :=
  match env.find? t.name with
  | some (.inductInfo v) => put env <| .inductInfo {v with
      isImpredicative := t.isImpredicative, isK := t.isK, hasProjections := t.hasProjections
      hasEta := t.hasEta, hasLargeElim := t.hasLargeElim}
  | _ => env

/-- `p` with the flags of the block `all`, which an edit to `before` changed. The flags
of an ordinary `inductive` command follow the edit. Flags that the source states
itself, with `Lean.addDecl`, stay, and so do those of a block that is too broken to
infer them for. `run` runs a task in the scope of the edit. -/
def Program.reflag (p before : Program) (all : List Name)
    (run : TermElabM (List InductiveType) -> IO (List InductiveType)) : IO Program := do
  let inferred? (p : Program) : IO (Option (List InductiveType)) := do
    let (first, types) <- block p.env all
    try some <$> run (inferFlags first.numParams types) catch _ => return none
  unless (<- inferred? before) == some (<- block before.env all).2 do return p
  return {p with env := ((<- inferred? p).getD []).foldl setFlags p.env}

/-- `p` with the recursors that the kernel generates for the block `all`, as
`Lean.Replay` does when it checks the export, or `none` if the kernel rejects the
block. -/
def Program.regenerate? (p : Program) (all : List Name) : IO (Option Program) := do
  let (first, types) <- block p.env all
  let old := recursors p.env all
  let members := all ++ types.flatMap (fun t => t.ctors.map Constructor.name) ++ old.toList
  let cleared := members.foldl drop p.env
  let decl := Declaration.inductDecl first.levelParams first.numParams types first.isUnsafe
  let .ok env := cleared.addDeclCore 0 0 decl none | return none
  let new := recursors env all
  -- A recursor that the block no longer has stays only for the constants that use it.
  let used (r : Name) := p.locals.any fun n =>
    !members.contains n && (env.find? n).any (fun c => c.getUsedConstantsAsSet.contains r)
  let (kept, gone) := (old.filter (fun n => !new.contains n)).partition used
  let locals := p.locals.filter (fun n => !gone.contains n)
  -- New recursors follow the rest of the block.
  let index := locals.size - locals.reverse.findIdx members.contains
  let fresh := (new.filter (fun n => !old.contains n)).filterMap env.find?
  {p with env := (kept.filterMap p.env.find?).foldl put env, locals}.insert index fresh first.name

/-- `p` with the recursors of every block from `p.locals[index]` on. They can depend on
everything before them, for example on a type through which the block nests. The
checkers stop at the first block that the kernel rejects, and the kernel need not
terminate on a later one that nests through it. -/
def Program.regenerateFrom (p : Program) (index : Nat) : IO Program := do
  let mut p := p
  for n in p.locals[index:] do
    if let some (.inductInfo v) := p.env.find? n then
      if v.all.head? == some n then
        let some next <- p.regenerate? v.all | break
        p := next
  return p

end Worker

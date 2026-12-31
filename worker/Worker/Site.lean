/- Paths from a declaration to its subterms. -/
module
public import Lean

public section

open Lean Elab Term Meta

namespace Worker

/-- The part of a declaration that an edit changes. -/
inductive Root where
  | type | value
  deriving BEq, FromJson, ToJson

/-- One step into a subterm or universe level. -/
inductive Step where
  | function | argument | lamType | lamBody | forallType | forallBody
  | letType | letValue | letBody | projStruct | mdataExpr
  | sortLevel | constLevel : Nat -> Step
  | levelBase | levelMaxLeft | levelMaxRight | levelImaxLeft | levelImaxRight
  deriving BEq, FromJson, ToJson

def Step.isLevel : Step -> Bool
  | .sortLevel | .constLevel _ | .levelBase
  | .levelMaxLeft | .levelMaxRight | .levelImaxLeft | .levelImaxRight => true
  | _ => false

/-- A path from a declaration's type or value to one subterm or universe level under `depth` binders. -/
structure Site where
  declaration : Name
  root : Root
  path : Array Step
  depth : Nat
  deriving FromJson, ToJson

def Site.isLevel (s : Site) : Bool :=
  s.path.back?.any Step.isLevel

/-- One universe level of a term or level: the step to it and how to replace it. -/
structure LevelBranch (alpha : Type) where
  step : Step
  level : Level
  replace : Level -> alpha

/-- The universe levels of a sort or constant and how to replace them. -/
def exprLevels (e : Expr) : Array (LevelBranch Expr) :=
  match e with
  | .sort l => #[.mk .sortLevel l Expr.sort]
  | .const c us => us.toArray.mapIdx fun i l => .mk (.constLevel i) l (fun l' => .const c (us.set i l'))
  | _ => #[]

def levelBranches (l : Level) : Array (LevelBranch Level) :=
  match l with
  | .max a b =>
    #[.mk .levelMaxLeft a (fun a => .max a b),
      .mk .levelMaxRight b (.max a)]
  | .imax a b =>
    #[.mk .levelImaxLeft a (fun a => .imax a b),
      .mk .levelImaxRight b (.imax a)]
  | .succ _ =>
    let base := l.getLevelOffset
    let k := l.getOffset
    if base.isMax || base.isIMax then
      #[.mk .levelBase base (fun b => b.addOffset k)]
    else #[]
  | _ => #[]

/-- The binder that a branch enters: its type and kind, and for a `let` its value and whether
it is non-dependent. -/
structure Binder where
  type : Expr
  info : BinderInfo := .default
  value : Option Expr := none
  nondep : Bool := false

/-- One child of a term: the step to it, how to replace it and the binder it is under. -/
structure Branch where
  step : Step
  expr : Expr
  replace : Expr -> Expr
  binder : Option Binder := none
  expected : Option Expr := none

-- A branch supplies both the traversal and its inverse. The inverse always
-- starts from the original node, so shared occurrences outside this path stay intact.
def branches (e : Expr) : Array Branch :=
  match e with
  | .app f a =>
    #[.mk .function f (fun f => e.updateApp! f a) none none,
      .mk .argument a (e.updateApp! f) none none]
  | .lam _ t b bi =>
    #[.mk .lamType t (fun t => e.updateLambdaE! t b) none none,
      .mk .lamBody b (e.updateLambdaE! t) (some {type := t, info := bi}) none]
  | .forallE _ t b bi =>
    #[.mk .forallType t (fun t => e.updateForallE! t b) none none,
      .mk .forallBody b (e.updateForallE! t) (some {type := t, info := bi}) none]
  | .letE _ t v b nd =>
    #[.mk .letType t (fun t => e.updateLetE! t v b) none none,
      .mk .letValue v (fun v => e.updateLetE! t v b) none (some t),
      .mk .letBody b (e.updateLetE! t v) (some {type := t, value := some v, nondep := nd}) none]
  | .proj _ _ s => #[.mk .projStruct s e.updateProj! none none]
  | .mdata _ b => #[.mk .mdataExpr b e.updateMData! none none]
  | _ => #[]

/-- Enters the branch's binder, if any, as a local named `x<i>` that no
constant, local or universe in scope already uses. -/
def Branch.enter (b : Branch) (xs : Array Expr) (k : Array Expr -> TermElabM alpha) :
    TermElabM alpha := do
  let some binder := b.binder | return <- k xs
  let mut i := xs.size + 1
  let mut n := Name.mkSimple s!"x{i}"
  while (<- getEnv).contains n || ((<- getLCtx).findFromUserName? n).isSome ||
      (<- getLevelNames).contains n do
    i := i + 1
    n := Name.mkSimple s!"x{i}"
  let t := binder.type.instantiateRev xs
  if let some v := binder.value then
    withLetDecl n t (v.instantiateRev xs) (Function.comp k xs.push) (nondep := binder.nondep)
  else
    withLocalDecl n binder.info t (Function.comp k xs.push)

/-- The expression at `root` of `info`, if it has one, and how to replace it. A
constructor states how many fields its type has. -/
def rootOf? : ConstantInfo -> Root -> Option (Prod Expr (Expr -> ConstantInfo))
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

end Worker

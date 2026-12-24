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

/-- One step into a subterm. -/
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

/-- One child of a term: the step to it, how to replace it and the binder it is under. -/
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

end Worker

/- What the kernel and Lean decide again after an edit to an inductive type. -/
import Tests.Basic

open Lean Worker

namespace Tests

/-- `L`, and `T` that nests through it. No command derived declarations from `T`. -/
def nested := "import Lean
open Lean Elab Command
inductive L (\u03b1 : Type) where | nil : L \u03b1 | cons : \u03b1 \u2192 L \u03b1 \u2192 L \u03b1
run_cmd liftCoreM do
  let node := {name := `T.node, type := .forallE `a (.app (.const `L []) (.const `T [])) (.const `T []) .default}
  addDecl <| .inductDecl [] 0 [{
    name := `T, type := .sort 1, ctors := [node]
    isImpredicative := false, isK := false, hasProjections := false, hasEta := false
    hasLargeElim := true}] false
"

def hasEta (p : Program) (name : Name) : Bool :=
  match p.env.find? name with
  | some (.inductInfo v) => v.hasEta
  | _ => false

#eval show IO Unit from do
  let p <- program nested
  let field := fun reply => edited p `T.node reply #[.forallType]
  let recursors := fun (p : Program) => (names p).filter (fun n => n.startsWith "T.rec")
  expect (recursors p) ["T.rec", "T.rec_1"]
  -- The kernel generates the recursors of an edited type again.
  for (reply, expected) in [("T", ["T.rec"]), ("L (L T)", ["T.rec", "T.rec_1", "T.rec_2"])] do
    let .ok q <- field reply | throw (IO.userError "refused")
    expect (recursors q) expected
    expect (<- accepted q) true
  expect (<- outcome (field "T \u2192 T")) "rejected"
  -- The checkers never see metadata, so it must not change a recursor either.
  expect (<- outcome (edited p `T.node "no_index (L T \u2192 T \u2192 T)")) "accepted"
  -- An edit also changes the recursors of a later type that nests through it.
  expect (<- outcome (edited p `L.cons "let y := x1; y" #[.forallBody, .forallType] 1)) "accepted"
  -- On `T`, the kernel would not terminate after it rejects this `L`.
  let own : Array Step := #[.forallBody, .forallBody, .forallType, .argument]
  expect (<- outcome (edited p `L.cons "let y := x1; y" own 2)) "rejected"
  -- Flags that the source states stay, even where the command would infer others.
  let .ok q <- edited p `T.node "Nat \u2192 T" | throw (IO.userError "refused")
  expect (hasEta q `T) false

-- The flags of an `inductive` command follow an edit.
#eval show IO Unit from do
  let p <- program "inductive S where | mk : Nat \u2192 S\n"
  let .ok q <- edited p `S.mk "S \u2192 S" | throw (IO.userError "refused")
  expect (hasEta p `S, hasEta q `S) (true, false)

-- A rejected constructor states the fields of its new type.
#eval show IO Unit from do
  let p <- program "inductive N where | zero : N | succ : N \u2192 N\n"
  let .ok q <- edited p `N.succ "let y := N; y \u2192 N" | throw (IO.userError "refused")
  let some (.ctorInfo succ) := q.env.find? `N.succ | throw (IO.userError "no constructor")
  expect (succ.numFields, <- accepted q) (0, false)

end Tests

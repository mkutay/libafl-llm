/- What a reply can see and what becomes of it. -/
import Tests.Basic

open Lean Worker

namespace Tests

#eval show IO Unit from do
  let p <- program choose
  let site : Array Step := #[.lamBody, .lamBody]
  let cases := [("x2", "accepted"), ("(fun y => y) x2", "unchanged"), ("x1", "rejected"),
    ("match x2 with | y => y", "accepted"), ("let z := x2; z", "accepted"),
    ("x2 : x1", "accepted"), ("x1 : Type", "rejected"), ("x2 : Type", "invalid"), ("x2) (x2", "invalid"),
    ("x2 +", "invalid"), ("sorry", "invalid"), ("(_ : x1)", "invalid"),
    ("x3", "out of scope"), ("(fun (_ : Sort w) => x2) PUnit.{w}", "out of scope"), ("choose x1 x2", "out of scope")]
  for (reply, expected) in cases do
    expect (reply, <- outcome (edited p `choose reply site 2 .value)) (reply, expected)

-- A reply sees what the command that declares its site sees.
#eval show IO Unit from do
  let p <- program "namespace A\ndef b : Nat := 1\nend A\nopen A in\ndef c : Nat := 2\n
    namespace A\ndef d : Nat := 3\nend A\n"
  expect (<- outcome (edited p `A.d "b" (root := .value))) "accepted"
  expect (<- outcome (edited p `c "A.b" (root := .value))) "accepted"
  expect (<- outcome (edited p `A.b "A.d" (root := .value))) "out of scope"

-- Lean's helper declarations go before the edited one, but axioms are refused.
#eval show IO Unit from do
  let p <- program "def a : Nat := 1\ndef b : Nat := 2\n"
  let .ok q <- edited p `b "match a with | 0 => a | n + 1 => n" (root := .value)
    | throw (IO.userError "refused")
  expect ((names q).head?, (names q).getLast?) (some "a", some "b")
  expect ((names q).length > 2 : Bool) true
  expect (<- accepted q) true
  let t <- program "theorem t : 1 = 1 := rfl\n"
  expect (<- outcome (edited t `t "by native_decide" (root := .value))) "invalid"

-- Later declarations are checked against the edit.
#eval show IO Unit from do
  let p <- program "def a : Nat := 1\ntheorem t : a = 1 := rfl\n"
  expect (<- outcome (edited p `a "0 + 1" (root := .value))) "accepted"
  expect (<- outcome (edited p `a "2" (root := .value))) "rejected"

-- Lean reads a reply as a source of its own, so a message about the reply points
-- into it, here the warning for a deprecated constant.
#eval show IO Unit from do
  let p <- program "def old : Nat := 1\n@[deprecated old (since := \"2026-01-01\")] def older : Nat := 1\n
    def a : Nat := 0\n"
  let (env, scope) <- p.scope `a
  let (positions, _) <- runTerm env scope `a [] do
    discard <| readTerm #[] "id older"
    return (<- Core.getMessageLog).toList.map (fun m => m.pos)
  expect positions [{line := 1, column := 3}]

-- Universe-level edits reach the kernel unsimplified and check universe scope.
#eval show IO Unit from do
  let p <- program "universe u\ndef sameLevel (\u03b1 : Sort u) (a : \u03b1) : @Eq.{u} \u03b1 a a := @Eq.refl.{u} \u03b1 a\n"
  let site : Array Step := #[.lamBody, .lamBody, .function, .function, .constLevel 0]
  let cases := [
    ("u", "unchanged"),
    ("max u 0", "accepted"),
    ("imax 0 u", "accepted"),
    ("imax (u + 1) u", "rejected"),
    ("u + 1", "rejected"),
    ("0", "rejected"),
    ("w", "out of scope"),
    ("x1", "out of scope"),
    ("_", "invalid"),
    ("u +", "invalid")
  ]
  for (reply, expected) in cases do
    expect (reply, <- outcome (edited p `sameLevel reply site 2 .value)) (reply, expected)

end Tests

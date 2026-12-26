/- The declarations an edit affects and the exports a checker sees. -/
import Tests.Basic
import LeanExport.Parse

open Lean Worker

namespace Tests

#eval show IO Unit from do
  let p <- program "def a : Nat := 1
def b : Nat := 2
def c : Nat := a + 1
theorem t : c = 2 := rfl
def d : Nat := b
"
  expect (p.affected #[`a]) #[`a, `c, `t]

#eval show IO Unit from do
  let p <- program "mutual
  inductive A where | base | next : B -> A
  inductive B where | wrap : A -> B
end
def first := A.base
def second := B.wrap first
def other : Nat := 1
"
  let affected := p.affected #[`A.next]
  for n in #[`A, `B, `A.base, `A.next, `B.wrap, `A.rec, `B.rec, `first, `second] do
    expect (n, affected.contains n) (n, true)
  expect (affected.contains `other) false

/-- The local declarations of an export and whether the checker accepts it. -/
def checkExport (path : System.FilePath) (locals : Array Name) : IO (Prod (Array Name) Bool) := do
  let env <- IO.FS.withFile path .read fun h => LeanExport.parseStream (.ofHandle h)
  let checker := (<- IO.appDir) / "leanchecker"
  let out <- IO.Process.output {cmd := checker.toString, args := #["--from-export", path.toString]}
  return (env.constOrder.filter locals.contains, out.exitCode == 0)

#eval show IO Unit from IO.FS.withTempFile fun _ path => do
  let headers <- IO.mkRef {}
  let state <- IO.mkRef {}
  let all := #[`a, `b, `t]
  let part := #[`a, `t]
  let check (request : Request) (names : Array Name) (accept : Bool) : IO Unit := do
    let .exported <- respond headers state request path | throw (IO.userError "expected export")
    expect (<- checkExport path all) (names, accept)
  let text := "def a : Nat := 1\ndef b : Nat := 2\ntheorem t : a = 1 := rfl\n"
  check (.source {name := "test", text}) all true
  let .remembered <- respond headers state (.remember "p") path | throw (IO.userError "missing parent")
  let site := {declaration := `a, root := .value, path := #[], depth := 0 : Site}
  let parentPart : Request <- IO.ofExcept (fromJson? (json% {"part":{"parent":"p","declaration":"a"}}))
  let wholeRequest : Request <- IO.ofExcept (fromJson? (json% "whole"))
  for (reply, accept) in [("0 + 1", true), ("2", false)] do
    check (.edit {parent := "p", site, reply}) part accept
    check parentPart part true
    check wholeRequest all accept
  -- The reply depends on a, but an edit to b does not affect t.
  check (.edit {parent := "p", site := {site with declaration := `b}, reply := "a"}) #[`a, `b] true

end Tests

/- Loading sources and finding their sites. -/
import Tests.Basic

open Lean Worker

namespace Tests

#eval show IO Unit from do
  let p <- program "theorem a : True := .intro\ndef b := a\n"
  expect (names p) ["a", "b"]
  expect (<- accepted p) true

-- Sources that do not elaborate or declare nothing to check are errors.
#eval show IO Unit from do
  for text in ["def a : Nat := true", "example := 1", "import Missing"] do
    let failed <- try discard (program text); pure false catch _ => pure true
    expect failed true

#eval show IO Unit from do
  let found <- (<- program choose).inspect
  expect (found.targets, found.eligible.size) (1, 1)
  let sites := found.eligible.flatten
  let terms := (sites.filter (fun s => s.site.root == .value)).map Prepared.original
  expect terms.toList ["@(fun (\u03b1 : Type) (a : \u03b1) => (fun (x : \u03b1) => x) a)", "Type",
    "@(fun (a : x1) => (fun (x : x1) => x) a)", "x1", "(fun (x : x1) => x) x2",
    "@(fun (x : x1) => x)", "x1", "x3", "x2"]
  -- A prompt shows the binders in scope and the type that the site needs.
  let some last := sites.back? | throw (IO.userError "no site")
  expect last.locals #[`x1, `x2]
  expect last.context
    "variable (x1 : Type) (x2 : x1)\n\n-- Expected type of the replacement\n#check (x1)\n\n"

-- The names of binders avoid those of constants.
#eval show IO Unit from do
  let found <- (<- program "def x1 := 0\ndef f (n : Nat) := n\n").inspect
  let locals := found.eligible.flatten.flatMap Prepared.locals
  expect (locals.contains `x1, locals.contains `x2) (false, true)

end Tests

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
  let valueSites := sites.filter (fun s => s.site.root == .value)
  let terms := (valueSites.filter (fun s => s.kind == .term)).map Prepared.original
  let levels := (valueSites.filter (fun s => s.kind == .level)).map Prepared.original
  expect terms.toList ["@(fun (\u03b1 : Type) (a : \u03b1) => (fun (x : \u03b1) => x) a)", "Type",
    "@(fun (a : x1) => (fun (x : x1) => x) a)", "x1", "(fun (x : x1) => x) x2",
    "@(fun (x : x1) => x)", "x1", "x3", "x2"]
  expect levels.toList ["1"]
  -- A prompt shows the binders in scope and the type that the site needs.
  let some last := sites.back? | throw (IO.userError "no site")
  expect last.locals #[`x1, `x2]
  expect last.context
    "variable (x1 : Type) (x2 : x1)\n\n-- Expected type of the replacement\n#check (x1)\n\n"

-- Universe levels in sorts and constants are visited with their sub-levels and context.
#eval show IO Unit from do
  let poly := "universe u v\ndef pair (\u03b1 : Sort (max u (imax v u))) (a : \u03b1) : @Eq.{max u (imax v u)} \u03b1 a a := @Eq.refl.{max u (imax v u)} \u03b1 a\n"
  let found <- (<- program poly).inspect
  let sites := found.eligible.flatten
  let constLevels := sites.filter fun s =>
    s.site.root == .value && s.site.path.contains (.constLevel 0)
  expect (constLevels.map Prepared.original).toList ["max u (imax v u)", "u", "imax v u", "v", "u"]
  let some first := constLevels[0]? | throw (IO.userError "missing constant level site")
  expect first.site.depth 2
  expect first.universes [`u, `v]
  expect first.locals #[`x1, `x2]
  expect (first.context.startsWith "universe u v\nvariable (x1 : Sort (max u (imax v u))) (x2 : x1)\n\n-- Term whose universe level is being replaced\n#check (@Eq.refl.{max u (imax v u)} : ") true

-- The names of binders avoid those of constants.
#eval show IO Unit from do
  let found <- (<- program "def x1 := 0\ndef f (n : Nat) := n\n").inspect
  let locals := found.eligible.flatten.flatMap Prepared.locals
  expect (locals.contains `x1, locals.contains `x2) (false, true)

-- Roots with more than `maxEligible` sites are sampled evenly across the whole
-- walk instead of stopping after the first 128 in preorder, so deep binder bodies
-- at the end of a declaration remain reachable.
#eval show IO Unit from do
  let binders := String.intercalate " " ((List.range 20).map fun i => s!"(a{i} : Nat)")
  let sum := String.intercalate " + " ((List.range 35).map fun i => s!"a{i % 20}")
  let src := s!"def deep {binders} : Nat := {sum}\n"
  let found <- (<- program src).inspect
  let valueSites := found.eligible.flatten.filter (fun s => s.site.root == .value)
  expect valueSites.size maxEligible
  expect (found.sites > 2 * maxEligible : Bool) true
  let maxDepth := valueSites.foldl (fun d s => Nat.max d s.site.depth) 0
  expect maxDepth 20
  let deepCount := (valueSites.filter (fun s => s.site.depth == 20)).size
  expect (deepCount > maxEligible / 2 : Bool) true

end Tests

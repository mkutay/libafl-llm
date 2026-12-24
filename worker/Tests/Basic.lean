/- What the tests share. They run while Lean elaborates them. -/
import Worker

open Lean Worker

namespace Tests

def expect [BEq alpha] [Repr alpha] (actual expected : alpha) : IO Unit :=
  unless actual == expected do
    throw (IO.userError s!"expected {repr expected}, got {repr actual}")

def program (text : String) : IO Program := do
  load (<- IO.mkRef {}) {name := "test", text}

def names (p : Program) : List String := p.locals.toList.map toString

/-- Whether this release's official checker accepts the export of `p`. -/
def accepted (p : Program) : IO Bool :=
  IO.FS.withTempFile fun _ path => do
    p.export path
    let checker := (<- IO.appDir) / "leanchecker"
    let out <- IO.Process.output {cmd := checker.toString, args := #["--from-export", path.toString]}
    return out.exitCode == 0

/-- `reply` at the subterm of `declaration` that `path` leads to. -/
def edited (p : Program) (declaration : Name) (reply : String) (path : Array Step := #[])
    (depth := 0) (root := Root.type) : IO (Except Refusal Program) :=
  p.edit {parent := "", site := {declaration, root, path, depth}, reply}

/-- The kind of refusal, or whether the checker accepts the edited program. -/
def outcome (result : IO (Except Refusal Program)) : IO String := do
  match <- result with
  | .ok p => return if <- accepted p then "accepted" else "rejected"
  | .error (.invalid _) => return "invalid"
  | .error (.outOfScope _) => return "out of scope"
  | .error .unchanged => return "unchanged"

def choose := "def choose (\u03b1 : Type) (a : \u03b1) : \u03b1 := (fun x => x) a\n"

end Tests

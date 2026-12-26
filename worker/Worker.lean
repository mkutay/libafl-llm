/- The worker keeps elaborated programs and answers one JSON request per line. -/
module
public import Worker.Edit
public import Worker.Inspect
public import Worker.Load

public section

open Lean

namespace Worker

/-- The part of a remembered program that an edit can affect. -/
structure Part where
  parent : String
  declaration : Name
  deriving FromJson

inductive Request where
  /-- Elaborate a source and export it. -/
  | source : Source -> Request
  /-- Edit a remembered program and export the affected declarations. -/
  | edit : Edit -> Request
  /-- Export what an edit to a declaration of a remembered program can affect,
  without editing it. -/
  | part : Part -> Request
  /-- Export the whole current program. -/
  | whole
  /-- Find the sites of the current program. -/
  | inspect
  /-- Keep the current program under a name, so that edits can start from it. -/
  | remember : String -> Request
  deriving FromJson

inductive Answer where
  | exported
  | remembered
  | sites : Sites -> Answer
  | refused : Refusal -> Answer
  | error : String -> Answer
  deriving ToJson

structure State where
  /-- The program produced by the last successful source or edit. -/
  current : Option Program := none
  remembered : Std.HashMap String Program := {}

def respond (headers : Headers) (state : IO.Ref State) (request : Request)
    (path : System.FilePath := "input.ndjson") : IO Answer := do
  let current : IO Program := do
    let some p := (<- state.get).current | throw (IO.userError "no current export")
    return p
  let remembered (parent : String) : IO Program := do
    let some p := (<- state.get).remembered[parent]? | throw (IO.userError "missing parent")
    return p
  let publish (p : Program) (names : Array Name) : IO Answer := do
    p.export path names
    state.modify fun s => {s with current := some p}
    return .exported
  match request with
  | .source src =>
    let p <- load headers src
    publish p p.locals
  | .edit change =>
    let p <- remembered change.parent
    match <- p.edit change with
    | .ok edited =>
      let before := NameSet.ofArray p.locals
      let changed := (edited.locals.filter fun n => !before.contains n).push change.site.declaration
      publish edited (edited.affected changed)
    | .error refusal => return .refused refusal
  | .part part =>
    let p <- remembered part.parent
    p.export path (p.affected #[part.declaration])
    return .exported
  | .whole =>
    (<- current).export path
    return .exported
  | .inspect => return .sites (<- (<- current).inspect)
  | .remember name =>
    let p <- current
    state.modify fun s => {s with remembered := s.remembered.insert name p}
    return .remembered

def run : IO Unit := do
  initSearchPath (<- findSysroot)
  let headers <- IO.mkRef {}
  let state <- IO.mkRef {}
  let input <- IO.getStdin
  let output <- IO.getStdout
  -- Seed commands and term elaborators share neither the protocol input nor output.
  let empty <- IO.mkRef { : IO.FS.Stream.Buffer }
  IO.withStdin (.ofBuffer empty) <| IO.withStdout (<- IO.getStderr) do
    repeat
      let line <- input.getLine
      if line.isEmpty then break
      let answer <- try
        respond headers state (<- IO.ofExcept (Json.parse line >>= fromJson?))
      catch e => pure (.error e.toString)
      output.putStrLn (toJson answer).compress
      output.flush

end Worker

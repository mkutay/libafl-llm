/- Elaborates a Lean source into a program. -/
module
public import Worker.Inductive
-- `Environment.base` is private and holds the kernel environment of a command.
import all Lean.Environment

public section

open Lean Elab

namespace Worker

structure Source where
  name : String
  text : String
  deriving FromJson

-- Cache only the state before the first command. Even files with the same
-- declarations must elaborate independently, with their own import headers.
abbrev Headers := IO.Ref (Std.HashMap (Array Import) Environment)

def checkMessages (messages : MessageLog) : IO Unit := do
  if messages.hasErrors then
    let errors <- (messages.toList.filter (fun msg => msg.severity == .error)).mapM fun msg => msg.toString
    throw (IO.userError (String.intercalate "\n" errors))

/-- The state after `snap`'s command and after each later one. -/
partial def afterCommands (snap : Language.Lean.CommandParsedSnapshot)
    (states : Array Command.State) : Array Command.State :=
  let states := states.push snap.elabSnap.resultSnap.get.cmdState
  match snap.nextCmdSnap? with
  | some next => afterCommands next.get states
  | none => states

/-- `states` holds the state before each command, then the final one. Each
constant starts at the last of them whose environment holds neither it nor a
later constant, so its extension state concerns only constants it can see. -/
def commandStarts (states : Array Command.State) (locals : Array Name) :
    Std.HashMap Name (Prod Kernel.Environment Command.Scope) := Id.run do
  let mut starts := {}
  let mut i := locals.size
  for state in states.reverse do
    let declared := state.env.toKernelEnv
    while 0 < i do
      let n := locals[i - 1]!
      if (declared.find? n).isSome then break
      starts := starts.insert n (state.env.base.private, state.scopes.head!)
      i := i - 1
  return starts

/-- The constants that a file declares, in order. Lean's own list leaves out the
recursors for nested occurrences in a type that `Lean.addDecl` declared. -/
def localNames (env : Environment) : IO (Array Name) := do
  let kernel := env.toKernelEnv
  let listed := (<- env.getLocalConstantInfos).map AsyncConstantInfo.name
  return listed.flatMap fun n => match kernel.find? n with
    | some (.recInfo r) =>
      if r.all.getLast?.map mkRecName == some n then
        #[n] ++ (recursors kernel r.all).filter (fun name => !listed.contains name)
      else #[n]
    | _ => #[n]

def load (headers : Headers) (src : Source) : IO Program := do
  let ctx := Parser.mkInputContext src.text (src.name ++ ".lean")
  let (header, parser, messages) <- Parser.parseHeader ctx
  checkMessages messages
  let imports := HeaderSyntax.imports header
  let opts := ({} : Options).setBool `Elab.async false
  let base <- match (<- headers.get)[imports]? with
    | some env => pure env
    | none => do
      -- Lean resets this flag after each import. All headers load serially.
      unsafe enableInitializersExecution
      -- A file that starts with `module` would import theorems without their proofs.
      let (env, msgs) <- processHeaderCore 0 imports (isModule := false) opts messages ctx
        (mainModule := `Seed)
      checkMessages msgs
      headers.modify fun cache => cache.insert imports env
      pure env
  let initial := Command.mkState base {} opts
  let state <- IO.processCommandsIncrementally ctx parser initial none
  checkMessages state.commandState.messages
  let env := state.commandState.env
  let locals <- localNames env
  unless locals.any (fun n => (env.find? n).any root) do
    throw (IO.userError "no exportable declarations")
  let starts := commandStarts (afterCommands state.initialSnap #[initial]) locals
  return {header := base, env := env.toKernelEnv, locals, starts}

end Worker

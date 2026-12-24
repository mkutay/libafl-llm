/- An elaborated program: its declarations, their order and what each can see. -/
module
public import Lean
-- Lean keeps private how to change the constants of an environment without checking
-- them (`Kernel.Environment.add`), and without losing the extension state that
-- elaboration needs (`Environment.setCheckedSync`).
import all Lean.Environment
import LeanExport.Basic

public section

open Lean Elab

namespace Worker

/-- `env` with `c`, unchecked, in place of any constant of its name. -/
def put (env : Kernel.Environment) (c : ConstantInfo) : Kernel.Environment := env.add c

/-- `env` without the local constant `n`. -/
def drop (env : Kernel.Environment) (n : Name) : Kernel.Environment :=
  {env with constants := {env.constants with map₂ := env.constants.map₂.erase n}}

/-- An elaborated source file or a mutant of one. -/
structure Program where
  /-- The environment after the source's imports. -/
  header : Environment
  env : Kernel.Environment
  /-- Local constants in declaration order. -/
  locals : Array Name
  /-- For each local constant, Lean's state at the start of its command: the
  kernel environment, as only there does Lean keep the state of extensions such as
  instances, notation and structures, and the scope, whose namespace and open
  declarations resolve names. -/
  starts : Std.HashMap Name (Kernel.Environment × Command.Scope)

def Program.start (p : Program) (name : Name) : IO (Kernel.Environment × Command.Scope) := do
  let some start := p.starts[name]? | throw (IO.userError s!"no start for {name}")
  return start

/-- The environment at the start of `name`, together with `visible`: the
imports, the local constants before `name` and the extension state at the start
of its command. Also returns the scope of that command. -/
def Program.scope (p : Program) (name : Name) (visible : List ConstantInfo := []) :
    IO (Environment × Command.Scope) := do
  let (start, scope) ← p.start name
  let before := p.locals[p.locals.findIdx (· == name):].foldl drop p.env
  let {constants, ..} := visible.foldl put before
  return (p.header.setCheckedSync {start with constants}, scope)

/-- The inductive types declared together with `info`, if it is an inductive
type or a constructor. -/
def Program.block? (p : Program) : ConstantInfo → Option (List Name)
  | .inductInfo v => some v.all
  | .ctorInfo c => match p.env.find? c.induct with
    | some (.inductInfo v) => some v.all
    | _ => none
  | _ => none

/-- The local constant at which the scope of an edit to `info` ends. The kernel
checks an inductive block as a unit, before any of its constants. -/
def Program.boundary (p : Program) (info : ConstantInfo) : Name :=
  match p.block? info with
  | some all => (p.locals.find? (all.contains ·)).getD info.name
  | none => info.name

/-- The environment and scope in which an edit to `info` is elaborated. A
constructor also sees the inductive types of its block, as the kernel checks it. -/
def Program.siteScope (p : Program) (info : ConstantInfo) : IO (Environment × Command.Scope) :=
  let types := match info, p.block? info with
    | .ctorInfo _, some all => all.filterMap p.env.find?
    | _, _ => []
  p.scope (p.boundary info) types

/-- Whether the export starts from the local constant `info`: it is neither unsafe
nor partial, which con-leche and con-ron decline, and its name without any private
prefix is not internal. Lean generates internal declarations for its own use, such
as `_sunfold` and macro rules, which can use much of the `Lean` library; the export
holds them only if a root uses them. -/
def root (info : ConstantInfo) : Bool :=
  !info.isUnsafe && !info.isPartial && !(privateToUserName info.name).isInternal

/-- Exports the local roots with their dependencies. -/
def Program.export (p : Program) (path : System.FilePath) : IO Unit :=
  let roots := p.locals.filter fun n => (p.env.find? n).any root
  IO.FS.withFile path .write fun h =>
    IO.withStdout (.ofHandle h)
      (LeanExport.dumpEnv (Environment.ofKernelEnv p.env) (some roots.toList))

/-- Declarations whose type or value an edit replaces. The kernel generates
recursors, so an edit to an inductive type or a constructor regenerates them. -/
def editable : ConstantInfo → Bool
  | .defnInfo _ | .thmInfo _ | .opaqueInfo _ | .axiomInfo _ | .inductInfo _ | .ctorInfo _ => true
  | .quotInfo _ | .recInfo _ => false

/-- The local constant `name`, if it is a mutation target: an editable root. -/
def Program.target? (p : Program) (name : Name) : Option ConstantInfo := do
  guard (p.env.constants.map₂.contains name)
  let info ← p.env.find? name
  guard (root info && editable info)
  return info

/-- `p` with `constants` declared just before `p.locals[index]`, in the scope where
`name` starts. -/
def Program.insert (p : Program) (index : Nat) (constants : Array ConstantInfo) (name : Name) :
    IO Program := do
  let start ← p.start name
  let names := constants.map (·.name)
  return {p with
    env := constants.foldl put p.env
    locals := p.locals[:index].toArray ++ names ++ p.locals[index:].toArray
    starts := names.foldl (·.insert · start) p.starts}

end Worker

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

inductive PropStructure.{u, v} : Prop where
  | mk (aProof : PUnit.{u}) (someData : PUnit.{v}) (aSecondProof : PUnit.{u})
    (someMoreData : PUnit.{v}) (aProofAboutData : someMoreData = someMoreData)
    (aFinalProof : PUnit.{u})

/-! Projecting out of a proposition

The lean kernel allows projections out of propositions if they precede
all dependent data fields. Non-dependent data fields are not relevant.
-/
run_cmd Lean.Elab.Command.liftTermElabM do
  Lean.addDecl (.defnDecl {
    name := `projProp3
    levelParams := []
    type := .forallE `x (Lean.mkConst ``PropStructure [0, 1]) (Lean.mkConst ``PUnit [0]) .default
    value := .lam `x (Lean.mkConst ``PropStructure [0, 1]) (.proj ``PropStructure 2 (.bvar 0)) .default
    hints := .opaque
    safety := .safe
  })

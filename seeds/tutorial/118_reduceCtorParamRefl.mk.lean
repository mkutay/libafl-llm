-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
import Lean

def constType : Type → Type → Type := fun x _ => x

/-!
When checking inductives, we expect the kernel to reduce the types of constructor arguments in all
positive positions.
-/
-- Construct the declaration directly to control the constructor parameter types.
run_cmd Lean.Elab.Command.liftTermElabM do
  let arrow (dom codom : Lean.Expr) (n : Lean.Name := `x) : Lean.Expr :=
    Lean.mkForall n .default dom codom
  let decl : Lean.Declaration :=
    let n := `reduceCtorParamRefl
    .inductDecl (lparams := []) (nparams := 1) (isUnsafe := false) [{
      name := n
      isImpredicative := false, isK := false, hasProjections := true, hasEta := false, hasLargeElim := true
      type := arrow (.sort 1) (.sort 1)
      ctors := [{
          name := n ++ `mk
          type :=
            arrow (n := `α) (Lean.mkApp2 (Lean.mkConst ``id [3]) (.sort 2) (.sort 1)) <|
            arrow (arrow (.bvar 0) (Lean.mkApp2 (Lean.mkConst ``constType) ((Lean.mkConst n []).app (.bvar 1)) ((Lean.mkConst n []).app (.bvar 1)))) <|
            Lean.mkApp (Lean.mkConst n) (.bvar 1)
      }]
    }]
  Lean.addDecl decl

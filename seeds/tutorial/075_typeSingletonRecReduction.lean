-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive NewSingleton : Type where
  | mk : NewSingleton

/--
Because `NewSingleton` is a singleton, `NewSingleton.rec true x` reduces to
`true` even though `x` is a variable.
-/
def typeSingletonRecReduction : ∀ (x : NewSingleton),
  NewSingleton.rec true x = true := fun _ => rfl

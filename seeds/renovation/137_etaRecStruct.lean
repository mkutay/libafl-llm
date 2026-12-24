-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/--
Function eta between a recursor of a structure that is missing its major premise and a free
variable: `Prod.rec (fun b c => a (b, c))` eta-expands to `fun p => Prod.rec (fun b c => a (b, c)) p`,
whose body reduces, by structure eta on `p`, to `a (p.1, p.2)`, which is `a p`.
-/
theorem etaRecStruct : ∀ (a : Bool × Bool → Bool),
    @Prod.rec Bool Bool (fun _ => Bool) (fun b c => a (b, c)) = a :=
  fun a => Eq.refl a

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-- Function eta between a partially applied recursor with rule K and a free variable. -/
theorem etaRuleK : ∀ (a : true = true → Bool),
    @Eq (true = true → Bool) (@Eq.rec Bool true (fun _ _ => Bool) (a (Eq.refl true)) true) a :=
  fun a => Eq.refl a

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
structure CtorEtaT where
  val : Bool
  proof : True

/-- Function eta between a partially applied constructor and a free variable. -/
theorem etaCtor : ∀ (x : True → CtorEtaT), (CtorEtaT.mk (x True.intro).val) = x :=
  fun x => Eq.refl x

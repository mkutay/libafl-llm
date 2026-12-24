-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/-! A proof that has no weak head normal form (Coquand's paradox via `propext`) -/

theorem tautext {A B : Prop} (a : A) (b : B) : A = B := propext ⟨fun _ => b, fun _ => a⟩
def True' : Prop := ∀ A : Prop, A → A
def delta : True' → True' := fun z => z (True' → True') id z
def omega : True' := fun _ a => cast (tautext id a) delta
def Omega : True' := delta omega

noncomputable def andConst (h : True ∧ True) : Nat := And.rec (motive := fun _ => Nat) (fun _ _ => 1) h

/--
Structure eta on the major premise of `And.rec`, a proof of `True ∧ True` that has no weak head
normal form. With structure eta on the major before reducing it, this holds at once; reducing the
major first does not terminate. Proofs need not normalize, so eta has to come first.
-/
theorem andMajorNoWhnf : @Eq Nat (andConst (Omega _ ⟨.intro, .intro⟩)) 1 :=
  Eq.refl 1

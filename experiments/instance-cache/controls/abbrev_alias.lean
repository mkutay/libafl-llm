class CacheProbe (α : Type) where
instance : CacheProbe Nat := ⟨⟩

abbrev AliasNat := Nat
set_option trace.Meta.synthInstance.cache true
def prime : Unit := let _ : CacheProbe Nat := inferInstance; ()
def specimen : Unit :=
  let _ : CacheProbe AliasNat := inferInstance; ()

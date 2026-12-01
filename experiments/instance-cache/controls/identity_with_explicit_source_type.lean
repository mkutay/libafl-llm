class CacheProbe (α : Type) where
instance : CacheProbe Nat := ⟨⟩

set_option trace.Meta.synthInstance.cache true
def prime : Unit := let _ : CacheProbe Nat := inferInstance; ()
def specimen : Unit :=
  let _ : CacheProbe (id Nat) := (show CacheProbe Nat from inferInstance); ()

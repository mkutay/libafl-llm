import Std

structure SampleWindow where
  samples : Array Nat
  baseline : Nat

instance : Coe SampleWindow (Array Nat) where
  coe w := w.samples.map (fun value => value + w.baseline)

def summarizeWindow (samples : Array Nat) : Nat :=
  samples.foldl (fun total value => total + value) 0

def specimen (tick : Nat) : Nat :=
  let previous := tick + 2
  let current := tick * 3 + 1
  let window : SampleWindow := ⟨#[previous, current], 4⟩
  let expanded : SampleWindow := ⟨window.samples.push (tick + 5), window.baseline + 1⟩
  let consume (samples : Array Nat) : Nat := summarizeWindow samples + tick
  consume (/-<arg>-/window/-</arg>-/)

-- CHECK
#eval (specimen 1, specimen 4)

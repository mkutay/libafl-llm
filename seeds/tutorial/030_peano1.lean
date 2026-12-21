-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
def PN := ∀ α, (α → α) → (α → α)

def PN.zero : PN := fun α s z => z

def PN.succ : PN → PN := fun n α s z => s (n α s z)

def PN.lit0 := PN.zero

def PN.lit1 := PN.succ PN.lit0

def PN.lit2 := PN.succ PN.lit1

/-! Peano arithmetic: 2 = 2 -/
theorem peano1.{u} : ∀ (t : PN → Prop) (v : (n : PN) → t n), t PN.lit2.{u} :=
  fun t v => v PN.lit2.{u}

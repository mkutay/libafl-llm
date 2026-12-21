-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
def PN := ∀ α, (α → α) → (α → α)

def PN.zero : PN := fun α s z => z

def PN.succ : PN → PN := fun n α s z => s (n α s z)

def PN.lit0 := PN.zero

def PN.lit1 := PN.succ PN.lit0

def PN.lit2 := PN.succ PN.lit1

def PN.lit3 := PN.succ PN.lit2

def PN.lit4 := PN.succ PN.lit3

def PN.mul : PN → PN → PN := fun n m α s z => n α (m α s) z

/-! Peano arithmetic: 2 * 2 = 4 -/
theorem peano3.{u} : ∀ (t : PN → Prop) (v : (n : PN) → t n), t PN.lit4.{u} :=
  fun t v => v (PN.lit2.mul PN.lit2)

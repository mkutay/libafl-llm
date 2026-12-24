-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive MaybeProp.{u} : Sort u where
  | mk (field : PUnit.{u}) (proof : field = field) (tail : True)

/--
Projecting out the third field of a structure that may be a proposition, past a field that may be
data and that the second field depends on.
-/
def projMaybePropPast.{u} : MaybeProp.{u} → True := fun x => x.3

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
inductive MaybeProp.{u} : Sort u where
  | mk (field : PUnit.{u}) (proof : field = field) (tail : True)

/-- Projecting out the first field of a structure that may be a proposition. -/
def projMaybeProp.{u} : MaybeProp.{u} → PUnit.{u} := fun x => x.1

-- Adapted from Lean Kernel Arena’s Renovation.lean as a standalone file.
/--
A structure in `Sort u` with projections, eta and large elimination. It is not impredicative, as its
fields all live in `Sort u`; so it may have projections, and with eta, large elimination.
-/
inductive MaybeProp.{u} : Sort u where
  | mk (field : PUnit.{u}) (proof : field = field) (tail : True)

-- Adapted from Lean Kernel Arena’s Tutorial.lean as a standalone file.
inductive N : Type where
  | zero : N
  | succ : N → N

inductive ProjDataIndex : N → Prop where
  | mk (n : N) (p : True) : ProjDataIndex n

/--
The recursor for `ProjDataIndex` allows elimination into sort.
-/
noncomputable def projDataIndexRec := @ProjDataIndex.rec

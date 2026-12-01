structure StopIndex where
  value : Nat

structure RouteStop where
  index : StopIndex

structure Ticket where
  stop : RouteStop

instance : Coe Ticket RouteStop where
  coe ticket := ticket.stop

instance : Coe RouteStop StopIndex where
  coe stop := stop.index

def zoneFor (stop : StopIndex) : Nat :=
  stop.value / 4 + 1

def specimen (firstStop : Nat) (rider : Option Nat) : Nat :=
  let selected := rider.getD firstStop
  let ticket : Ticket := ⟨⟨⟨selected⟩⟩⟩
  zoneFor (/-<arg>-/ticket/-</arg>-/)

-- CHECK
#eval (specimen 2 none, specimen 1 (some 8))

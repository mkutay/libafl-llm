def payloadBytes (s : String.Slice) : Nat := s.utf8ByteSize

def specimen (label : String) (prefixText : String) : Nat :=
  let packetSize := payloadBytes (/-<arg>-/label/-</arg>-/)
  packetSize + 1

-- CHECK
#eval (specimen "π" "id/", specimen "node" "v:")

structure Label where
  group : String
  caption : String

def Label.render (label : Label) : String :=
  label.group ++ "/" ++ label.caption

instance : Coe Label String where
  coe := Label.render

def displayWidth (text : String) : Nat :=
  text.length

def specimen (caption : String) : Nat :=
  let label : Label := ⟨"docs", caption⟩
  displayWidth (/-<arg>-/label/-</arg>-/)

-- CHECK
#eval (specimen "intro", specimen "api")

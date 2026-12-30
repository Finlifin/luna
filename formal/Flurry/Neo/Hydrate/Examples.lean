import Flurry.Neo.Hydrate.Preservation

namespace Flurry.Neo.Hydrate.Examples

/-- Two separately emitted units. The caller's only definition of f is
the imported binding. Its PC32 use has the ELF end-of-field addend. -/
def caller : Product :=
  { sections := [{ kind := .textNormal, bytes := [0xe8,0,0,0,0,0xc3],
                   relocs := [{offset := 1,kind := 2,target := .imported 0,addend := -4}] }]
    exports := [{ name := "_start", sectionIdx := 0, size := 6 }]
    imports := [{ name := "f" }] }

def callee := Product.text "f" [0xc3]

def armCaller : Product :=
  { sections := [{ kind := .textNormal, bytes := le 0x94000000 4,
                   relocs := [{offset := 0,kind := 283,target := .imported 0}] }]
    exports := [{ name := "_start", sectionIdx := 0, size := 4 }]
    imports := [{ name := "f" }] }

def probe (cfg : Config) (ps : Products) (offsets : List Nat) : Option (Nat × Bytes) :=
  match link cfg ps with
  | .error _ => none
  | .ok im => do
    let bytes ← offsets.mapM fun i => im.fetch (im.entry+i)
    return (im.entry,bytes)

def rejection (cfg : Config) (ps : Products) : Option LinkError :=
  match link cfg ps with
  | .error e => some e
  | .ok _ => none

/- The callee starts at the next 16-byte boundary. The displacement
is 16-5 and the next byte still belongs to the caller. -/
set_option maxRecDepth 4096 in
example : probe {} [caller,callee] [0,1,2,3,4,5,16] =
    some (0x401000,[0xe8,11,0,0,0,0xc3,0xc3]) := by decide

set_option maxRecDepth 4096 in
example : probe {arch := .aarch64}
    [armCaller,Product.text "f" (le 0xd65f03c0 4)] [0,1,2,3,16] =
    some (0x410000,[4,0,0,0x94,0xc0]) := by decide

set_option maxRecDepth 4096 in
example : probe (Config.darwin .x86_64) [Product.text "main" [0xc3]] [0] =
    some (0x100000110,[0xc3]) := by decide

example : rejection {} [caller] = some (.missing "f") := by decide

example : rejection {} [caller,callee,callee] = some (.duplicate "f") := by decide

example : rejection {} [{caller with summary := {frame := 17,bound := some 16}}] =
    some .frameExceeded := by decide

example : rejection {} [
    { sections := [{kind := .dataRW,name := ".tbss"}] }] =
    some .tlsForbidden := by decide

example : probe {} [] [0] = none := by decide

example : (match patch26 0x94000000 134217728 with
    | .error .overflow => true
    | _ => false) = true := by decide

example : (match patch26 0x94000000 2 with
    | .error .overflow => true
    | _ => false) = true := by decide

example : (match patch26 0x94000000 (-134217728) with
    | .ok word => some word
    | .error _ => none) = some 0x96000000 := by decide

end Flurry.Neo.Hydrate.Examples

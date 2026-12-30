import Flurry.Neo.Hydrate.ELFRead

/-! Read a symbol span from Neo arm64 executables with a single __text
section after __PAGEZERO. nlist_64 has no size field. The caller supplies
the emitted byte count. This checks file provenance, not dyld or signatures. -/
namespace Flurry.Neo.Hydrate.MachORead
open ELFRead (Image word byte slice fileSize canonical expand)

structure Command where
  kind : Nat
  pos : Nat
  size : Nat

def commands (f : Image) (stop : Nat) : Nat → Nat → Option (List Command)
  | 0, pos => if pos = stop then some [] else none
  | n+1, pos => do
    guard (pos + 8 ≤ stop)
    let size := word f (pos+4) 4
    guard (8 ≤ size ∧ size % 8 = 0 ∧ pos + size ≤ stop)
    return ⟨word f pos 4, pos, size⟩ :: (← commands f stop n (pos+size))

structure Text where
  base : Nat
  limit : Nat
  addr : Nat
  offset : Nat
  size : Nat

def text (f : Image) (stop : Nat) (c : Command) : Option Text := do
  let w := fun j => word f (c.pos+j)
  guard (c.kind = 0x19 ∧ c.size = 152 ∧ w 64 4 = 1)
  guard (w 8 16 = 0x545845545f5f ∧ w 72 16 = 0x747865745f5f ∧ w 88 16 = w 8 16)
  guard (w 56 4 = 5 ∧ w 60 4 = 5 ∧ w 40 8 = 0 ∧ w 136 4 = 0x80000400)
  let t : Text := ⟨w 24 8,w 48 8,w 104 8,w 120 4,w 112 8⟩
  guard (t.base % 16384 = 0 ∧ t.limit ≤ w 32 8 ∧ t.base + w 32 8 ≤ 2^64)
  guard (stop ≤ t.offset ∧ t.offset + t.size ≤ t.limit ∧ t.limit ≤ fileSize f)
  guard (t.base + t.offset = t.addr ∧ t.addr % 4 = 0 ∧ t.size % 4 = 0)
  return t

/-- N_SECT is 0x0e. Public definitions also have N_EXT set. -/
def lookup (f : Image) (c : Command) (name : String) (external : Bool := true) : Option (List Nat) := do
  guard (c.size = 24 ∧ c.kind = 2)
  let w := fun j => word f (c.pos+j) 4
  let syms := w 8
  let count := w 12
  let strings := w 16
  let len := w 20
  guard (syms + 16*count ≤ strings ∧ strings + len ≤ fileSize f)
  let key := name.toUTF8.data.toList ++ [0]
  guard (!name.isEmpty && !(name.toList.contains (Char.ofNat 0)))
  let rows ← (List.range count).mapM fun i => do
    let p := syms + 16*i
    let j := word f p 4
    guard (j < len)
    if j + key.length ≤ len ∧ slice f (strings+j) key.length = some key then
      guard (word f (p+4) 1 = (if external then 15 else 14) ∧ word f (p+5) 1 = 1)
      return some (word f (p+8) 8)
    else return none
  return rows.filterMap id

def locate (f : Image) (name : String) (external : Bool := true) : Option (Text × List Nat) := do
  guard (canonical f && 32 ≤ fileSize f)
  guard (word f 0 4 = 0xfeedfacf ∧ word f 4 4 = 0x100000c ∧ word f 12 4 = 2)
  let stop := 32 + word f 20 4
  guard (stop ≤ fileSize f)
  let cmds ← commands f stop (word f 16 4) 32
  let zero :: code :: _ := cmds | none
  guard (zero.kind = 0x19 ∧ zero.size = 72 ∧ word f (zero.pos+64) 4 = 0)
  let [table] := cmds.filter (·.kind == 2) | none
  return (← text f stop code, ← lookup f table name external)

def readAt (f : Image) (t : Text) (va n : Nat) : Option Bytes :=
  if 0 < n ∧ va % 4 = 0 ∧ n % 4 = 0 ∧ t.addr ≤ va ∧ va+n ≤ t.addr+t.size ∧
     t.addr = t.base+t.offset ∧ va+n ≤ t.base+t.limit ∧ t.limit ≤ fileSize f then
    slice f (va-t.base) n
  else none

def fetch (f : Image) (name : String) (n : Nat) : Option Bytes :=
  match locate f name with
  | some (t,[va]) => readAt f t va n
  | _ => none

theorem origin {f : Image} {name : String} {n : Nat} {bs : Bytes}
    (ok : fetch f name n = some bs) :
    ∃ t va, locate f name = some (t,[va]) ∧ 0 < n ∧ va % 4 = 0 ∧ n % 4 = 0 ∧
      t.addr ≤ va ∧ va+n ≤ t.addr+t.size ∧ va+n ≤ t.base+t.limit ∧
      va-t.base = t.offset+(va-t.addr) ∧ bs.length = n ∧
      ((expand f).drop (va-t.base)).take n = bs := by
  unfold fetch at ok
  split at ok
  · rename_i t va found
    unfold readAt at ok
    split at ok
    · rename_i h
      obtain ⟨pos,aligned,width,lo,hi,eq,fit,_⟩ := h
      exact ⟨_,_,found,pos,aligned,width,lo,hi,fit,by omega,
        (ELFRead.slice_exact ok).2.1,ELFRead.slice_expand ok⟩
    · contradiction
  · contradiction

theorem ambiguous {f : Image} {name : String} {t : Text} {a b : Nat} {rest : List Nat}
    (many : locate f name = some (t,a::b::rest)) (n : Nat) :
    fetch f name n = none := by simp [fetch,many]

end Flurry.Neo.Hydrate.MachORead

import Flurry.Neo.Hydrate.Fold
import Flurry.Neo.Hydrate.Reloc

namespace Flurry.Neo.Hydrate

/-- The natural-number implementation separates placement from the final
64-bit overflow gate. -/
def align (cursor n : Nat) : Nat :=
  if n = 0 then cursor else
  if cursor % n = 0 then cursor else cursor + (n - cursor % n)

theorem align_ge (cursor n : Nat) : cursor ≤ align cursor n := by
  unfold align
  split
  · exact Nat.le_refl _
  · split <;> omega

theorem align_mod (cursor n : Nat) (hn : 0 < n) : align cursor n % n = 0 := by
  unfold align
  rw [ite_eq_right (Nat.ne_of_gt hn)]
  split
  · assumption
  · have hlt := Nat.mod_lt cursor hn
    rw [Nat.add_mod, Nat.mod_eq_of_lt (show n - cursor % n < n by omega)]
    rw [Nat.add_sub_of_le (Nat.le_of_lt hlt), Nat.mod_self]

structure Item where
  id : Id
  sec : Section
  alignment : Nat

def Item.make (cfg : Config) (i : Id) (s : Section) : Item :=
  let minimum := match s.kind with
    | .textHot => max 16 cfg.loopAlign
    | .textNormal => if s.loopHeader then max 16 cfg.loopAlign else 16
    | _ => 1
  ⟨i, s, max minimum (2^s.alignLog)⟩

def items (g : Graph) (p : Partition) : List Item :=
  (allIds g.ps).filterMap fun i =>
    if i ∈ g.live ∧ leader p i = i then
      (getSection g.ps i).map (Item.make g.cfg i)
    else none

structure Placed where
  item : Item
  addr : Nat

def Placed.stop (x : Placed) := x.addr + x.item.sec.size

structure Run where
  placed : List Placed
  stop : Nat

def assign (cursor : Nat) : List Item → Run
  | [] => ⟨[], cursor⟩
  | x :: xs =>
    let addr := align cursor x.alignment
    let rest := assign (addr + x.sec.size) xs
    ⟨⟨x, addr⟩ :: rest.placed, rest.stop⟩

theorem assign_monotone (cursor : Nat) (xs : List Item) :
    cursor ≤ (assign cursor xs).stop := by
  induction xs generalizing cursor with
  | nil => exact Nat.le_refl _
  | cons x xs ih =>
    have h := ih (align cursor x.alignment + x.sec.size)
    have ha := align_ge cursor x.alignment
    simp only [assign]
    omega

theorem assign_bounds (xs : List Item) (cursor : Nat) (p : Placed)
    (h : p ∈ (assign cursor xs).placed) :
    cursor ≤ p.addr ∧ p.stop ≤ (assign cursor xs).stop ∧ p.item ∈ xs := by
  induction xs generalizing cursor with
  | nil => simp [assign] at h
  | cons x xs ih =>
    simp only [assign, List.mem_cons] at h ⊢
    have ha := align_ge cursor x.alignment
    rcases h with rfl | hp
    · exact ⟨ha,assign_monotone _ _, Or.inl rfl⟩
    · obtain ⟨hl,hr,hm⟩ := ih _ hp
      exact ⟨by omega,hr,Or.inr hm⟩

theorem assign_ordered (xs : List Item) (cursor : Nat) :
    (assign cursor xs).placed.Pairwise (fun x y => x.stop ≤ y.addr) := by
  induction xs generalizing cursor with
  | nil => simp [assign]
  | cons x xs ih =>
    rw [assign, List.pairwise_cons]
    exact ⟨fun p h => (assign_bounds xs _ p h).1, ih _⟩

def strongest (xs : List Item) (minimum : Nat) : Nat :=
  xs.foldl (fun acc x => max acc x.alignment) minimum

structure Region where
  addr : Nat
  offset : Nat
  fileSize : Nat
  memSize : Nat
  writable : Bool
  executable : Bool
  deriving Repr

def Region.contains (r : Region) (addr : Nat) : Bool :=
  r.addr ≤ addr && addr < r.addr + r.memSize

def Region.valid (r : Region) : Bool :=
  !(r.writable && r.executable) && r.fileSize ≤ r.memSize &&
  r.addr + r.memSize ≤ 2^64 && r.offset + r.fileSize ≤ 2^64

def Region.separate (r s : Region) : Bool :=
  (r.addr + r.memSize ≤ s.addr || s.addr + s.memSize ≤ r.addr) &&
  (r.offset + r.fileSize ≤ s.offset || s.offset + s.fileSize ≤ r.offset)

structure Plan where
  g : Graph
  p : Partition
  placed : List Placed
  regions : List Region
  got : List Binding
  gotStart : Nat
  entry : Nat

def address (ps : List Placed) (p : Partition) (b : Binding) : Option Nat := do
  let item ← ps.find? (·.item.id == leader p b.id)
  return item.addr + b.offset

def Plan.gotSlot (plan : Plan) (b : Binding) : Nat :=
  let idx := plan.got.findIdx (·.name == b.name)
  if idx < plan.got.length then plan.gotStart + 8 * idx else 0

def gotBindings (g : Graph) : List Binding :=
  g.syms.reverse.filter fun b =>
    let used := b.name == g.entry.name ||
      g.live.any fun ix => match g.ps[ix.cgu]? with
        | none => false
        | some q => q.imports.any (·.name == b.name)
    used && (g.cfg.emitGot || ((g.ps[b.id.cgu]?).map (·.cffiTls)).getD false)

def placeCode (cfg : Config) (start : Nat) (xs : List Item) : Run :=
  let hot := xs.filter (·.sec.kind == .textHot)
  let normal := xs.filter (·.sec.kind == .textNormal)
  let cold := xs.filter (·.sec.kind == .textCold)
  let head := assign start (hot ++ normal)
  let size := max (head.stop - start) (if cfg.format = .elf then 1 else 4)
  if cold.isEmpty then {head with stop := start + size}
  else
    let boundary := if size >= cfg.page then cfg.page else 64
    let tail := assign (align (start + size) boundary) cold
    ⟨head.placed ++ tail.placed, tail.stop⟩

/-- Loader-view layout without debug, dynsym or cold profile inputs. ELF
reserves Ehdr + 5 PHDRs + the 48-byte build ID note. Mach-O reserves
three segment commands and LC_MAIN, a projection of the driver image.
No cryptographic or code-signing data is invented for this projection. -/
def layout (g : Graph) : Except LinkError Plan := do
  let cfg := g.cfg
  if cfg.base % cfg.page != 0 then throw LinkError.badPlacement
  let p := folds g
  let xs := items g p
  let ro : List Item := xs.filter (fun x => !x.sec.kind.code && !x.sec.kind.mutableData)
  let rw := xs.filter (·.sec.kind == .dataRW)
  let zero := xs.filter (·.sec.kind == .bssZero)
  let got := gotBindings g
  let base := cfg.base
  let (placed,regions,stop) : List Placed × List Region × Nat := match cfg.format with
    | .elf =>
      let r := assign (align (base+392) (strongest ro 64)) ro
      let start := align r.stop cfg.page
      let text := placeCode cfg start xs
      let roRegion : Region := ⟨base,0,r.stop-base,r.stop-base,false,false⟩
      let textSize := text.stop-start
      let rx : Region := ⟨start,start-base,textSize,textSize,false,true⟩
      (r.placed ++ text.placed,[roRegion,rx],text.stop)
    | .machO =>
      let text := placeCode cfg (align (base+272) 16) xs
      let cstr := fun (x : Item) =>
        x.sec.kind == SectionKind.rodata && [".cstring","__cstring",".rodata.str1.1"].contains x.sec.name
      let c := ro.filter cstr
      let k := ro.filter fun (x : Item) => !cstr x && x.sec.kind != SectionKind.ehFrame
      let eh := ro.filter (fun (x : Item) => x.sec.kind == SectionKind.ehFrame)
      let r := assign (align text.stop 8) (c ++ k ++ eh)
      let span := align r.stop cfg.page - base
      let rx : Region := ⟨base,0,span,span,false,true⟩
      (text.placed ++ r.placed,[rx],base+span)
  let start := align stop (strongest rw cfg.page)
  let data := assign start rw
  let gotStart := if got.isEmpty then data.stop else align data.stop 8
  let fileEnd := gotStart + got.length * 8
  let bssStart := if zero.isEmpty then fileEnd else align fileEnd (strongest zero 64)
  let bss := assign bssStart zero
  let writable : Region := ⟨start,start-base,fileEnd-start,max 1 (bss.stop-start),true,false⟩
  let all := placed ++ data.placed ++ bss.placed
  let some entry := address all p g.entry | throw LinkError.badEntry
  let some entrySec := getSection g.ps g.entry.id | throw LinkError.badEntry
  if !entrySec.kind.code || g.entry.offset >= entrySec.size then throw LinkError.badEntry
  if cfg.arch == Arch.aarch64 && entry % 4 != 0 then throw LinkError.badEntry
  if all.any (fun x => x.addr % (2^x.item.sec.alignLog) != 0) then throw LinkError.badPlacement
  return {g,p,placed := all,regions := regions ++ [writable],got,gotStart,entry}

end Flurry.Neo.Hydrate

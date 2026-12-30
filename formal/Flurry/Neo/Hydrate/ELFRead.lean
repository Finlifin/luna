import Flurry.Neo.Hydrate.Bytes

/-!
Read the bytes of a defined function from a *linked* static ELF64 file as
written by compiler-neo/hydrate/src/elf64_emit.fl. File coordinates are
derived independently from the section headers and the load commands.
A symbol with only a section address is insufficient. This deliberately
excludes dynamic linking, stripped files, extended numbering, overlapping
load pages and instruction fetches outside the symbol's file-backed range.
It gives a readback of a file, without assuming a particular kernel can
successfully execute every accepted file.
-/
namespace Flurry.Neo.Hydrate.ELFRead

/-- Each contiguous chunk stores its byte count and its little-endian
integer. A 64 KiB alignment gap can thus be supplied as actual zeroes
without requiring a 64 KiB cons chain during kernel reduction. -/
abbrev Image := List (Nat × Nat)

def fileSize : Image → Nat
  | [] => 0
  | (n,_) :: rest => n + fileSize rest

def canonical (file : Image) : Bool :=
  file.all fun (n,bits) =>
    0 < n && n < 2^64 && (bits == 0 || bits < 256^n)

def byte : Image → Nat → UInt8
  | [], _ => 0
  | (n,bits) :: rest, pos =>
    if pos < n then UInt8.ofNat (if bits = 0 then 0 else bits / 256^pos)
    else byte rest (pos - n)

def slice (file : Image) (p n : Nat) : Option Bytes :=
  if p + n ≤ fileSize file then
    some ((List.range n).map fun i => byte file (p + i))
  else none

theorem slice_exact {file : Image} {p n : Nat} {bs : Bytes} (ok : slice file p n = some bs) :
    p + n ≤ fileSize file ∧ bs.length = n ∧
    ∀ i, i < n → bs[i]? = some (byte file (p + i)) := by
  unfold slice at ok
  split at ok
  · rename_i fit
    cases ok
    refine ⟨fit, by simp, ?_⟩
    intro i hi
    simp [hi]
  · contradiction

/-- Callers first bound the enclosing fixed-size header, entry or table. -/
def word (file : Image) (p : Nat) : Nat → Nat
  | 0 => 0
  | n + 1 => word file p n + 256^n * (byte file (p+n)).toNat

structure Header where
  entry : Nat
  programs : Nat
  segments : Nat
  sections : Nat
  count : Nat

def machineId : Arch → Nat
  | .x86_64 => 62
  | .aarch64 => 183

def header (arch : Arch) (file : Image) : Option Header :=
  let size := fileSize file
  let w := word file
  let h : Header := ⟨w 24 8, w 32 8, w 56 2, w 40 8, w 60 2⟩
  if (canonical file && 64 ≤ size && size < 2^64) &&
      (w 0 4 == 0x464c457f && w 4 3 == 0x010102 &&
       w 16 2 == 2 && w 18 2 == machineId arch && w 20 4 == 1) &&
      (w 52 2 == 64 && w 54 2 == 56 && w 58 2 == 64) &&
      (0 < h.segments && h.segments < 0xffff && 0 < h.count && h.count < 0xff00) &&
      (64 ≤ h.programs && h.programs + h.segments * 56 ≤ size) &&
      (64 ≤ h.sections && h.sections + h.count * 64 ≤ size) then some h
  else none

structure Load where
  flags : Nat
  offset : Nat
  base : Nat
  filesz : Nat
  memsz : Nat
  align : Nat
  deriving Repr, DecidableEq

def Load.valid (seg : Load) (size page : Nat) : Bool :=
  seg.filesz ≤ seg.memsz && seg.offset + seg.filesz ≤ size &&
  seg.base + seg.memsz ≤ 2^64 && page ≤ seg.align &&
  seg.align &&& (seg.align - 1) == 0 &&
  seg.base % seg.align == seg.offset % seg.align &&
  seg.base % page == seg.offset % page

def Load.contains (seg : Load) (va len : Nat) : Bool :=
  seg.flags == 5 && seg.base ≤ va && va + len ≤ seg.base + seg.filesz

def pageSize : Arch → Nat
  | .x86_64 => 4096
  | .aarch64 => 65536

def programType (file : Image) (h : Header) (i : Nat) :=
  word file (h.programs + 56*i) 4

def loadAt (file : Image) (h : Header) (i : Nat) : Load :=
  let w := fun j => word file (h.programs + 56*i + j)
  ⟨w 4 4, w 8 8, w 16 8, w 32 8, w 40 8, w 48 8⟩

def Load.roundEnd (seg : Load) (page : Nat) :=
  ((seg.base + seg.memsz + page - 1) / page) * page

def ordered (page : Nat) (lo : Nat) : List Load → Bool
  | [] => true
  | seg :: rest => lo ≤ seg.base && ordered page (seg.roundEnd page) rest

def loadTable (arch : Arch) (file : Image) (h : Header) : Option (List Load) :=
  let indices := List.range h.segments
  let kind := programType file h
  let page := pageSize arch
  let loads := (indices.filter fun i => kind i == 1).map (loadAt file h)
  -- Exclude PT_INTERP, PT_DYNAMIC and unsupported load-time transformations.
  if (indices.all fun i => [1, 4, 6, 0x6474e551].contains (kind i)) &&
      loads.all (fun seg => seg.valid (fileSize file) page) &&
      ordered page 0 loads && loads.any (fun seg => seg.contains h.entry 1)
  then some loads
  else none

structure Section where
  kind : Nat
  flags : Nat
  addr : Nat
  offset : Nat
  size : Nat
  link : Nat
  entsize : Nat
  deriving Repr, DecidableEq

def sectionAt (file : Image) (h : Header) (i : Nat) : Section :=
  let w := fun j => word file (h.sections + 64*i + j)
  ⟨w 4 4, w 8 8, w 16 8, w 24 8, w 32 8, w 40 4, w 56 8⟩

structure Symbol where
  info : Nat
  shndx : Nat
  va : Nat
  len : Nat
  deriving Repr, DecidableEq

def symbolAt (file : Image) (table : Section) (i : Nat) : Symbol :=
  let w := fun j => word file (table.offset + 24*i + j)
  ⟨w 4 1, w 6 2, w 8 8, w 16 8⟩

def nameOffset (file : Image) (table : Section) (i : Nat) :=
  word file (table.offset + 24*i) 4

def nameBytes (name : String) : Bytes :=
  (name.toList.map (fun c => UInt8.ofNat c.toNat)) ++ [0]

def findSymbol (file : Image) (h : Header) (name : String) (table : Section) : Option Symbol :=
  let strings := sectionAt file h table.link
  let indices := List.range (table.size / 24)
  let pos := nameOffset file table
  let chars := name.toList
  let key := nameBytes name
  if (table.entsize == 24 && table.size % 24 == 0 && table.offset + table.size ≤ fileSize file) &&
      (0 < table.link && table.link < h.count && strings.kind == 3 &&
       strings.offset + strings.size ≤ fileSize file) &&
      (!chars.isEmpty && chars.all (fun c => 0 < c.toNat && c.toNat < 128)) &&
      indices.all (fun i => pos i < strings.size) then
    match indices.filter (fun i => pos i + key.length ≤ strings.size &&
        slice file (strings.offset + pos i) key.length == some key) with
    | [i] =>
      let s := symbolAt file table i
      if s.info % 16 == 2 && 0 < s.shndx && s.shndx < h.count && 0 < s.len
      then some s else none
    | _ => none
  else none

def symbol (file : Image) (h : Header) (name : String) : Option Symbol :=
  match (List.range h.count).filter (fun i => (sectionAt file h i).kind == 2) with
  | [i] => findSymbol file h name (sectionAt file h i)
  | _ => none

def Load.position (seg : Load) (va : Nat) := seg.offset + (va - seg.base)

def Section.position (sec : Section) (va : Nat) := sec.offset + (va - sec.addr)

def checked (file : Image) (sym : Symbol) (sec : Section) (seg : Load) : Option Bytes :=
  if 0 < sym.len ∧ sym.info % 16 = 2 ∧ sec.kind = 1 ∧ sec.flags = 6 ∧
      sec.offset + sec.size ≤ fileSize file ∧ sec.addr ≤ sym.va ∧
      sym.va + sym.len ≤ sec.addr + sec.size ∧
      seg.flags = 5 ∧ seg.filesz ≤ seg.memsz ∧ seg.offset + seg.filesz ≤ fileSize file ∧
      seg.base + seg.memsz ≤ 2^64 ∧ seg.base ≤ sym.va ∧
      sym.va + sym.len ≤ seg.base + seg.filesz ∧
      seg.position sym.va = sec.position sym.va then
    slice file (seg.position sym.va) sym.len
  else none

def aligned (arch : Arch) (s : Symbol) : Bool :=
  arch == .x86_64 || (s.va % 4 == 0 && s.len % 4 == 0)

def fetch (arch : Arch) (file : Image) (name : String) : Option Bytes :=
  match header arch file with
  | none => none
  | some h =>
    match loadTable arch file h, symbol file h name with
    | some loads, some sym =>
      if aligned arch sym then
        match loads.filter (fun s => s.contains sym.va sym.len) with
        | [seg] => checked file sym (sectionAt file h sym.shndx) seg
        | _ => none
      else none
    | _, _ => none

/-- The literal image denotes every file byte, including padding. Only
this proof layer needs to expand all the chunks into a single list. -/
def expand : Image → Bytes
  | [] => []
  | (n,bits) :: rest => le bits n ++ expand rest

@[simp] theorem expand_size (file : Image) : (expand file).length = fileSize file := by
  induction file with
  | nil => rfl
  | cons head file ih => cases head; simp [expand, fileSize, ih]

theorem get_le (bits n i : Nat) (lt : i < n) :
    (le bits n)[i]? = some (UInt8.ofNat (bits / 256^i)) := by
  induction n generalizing bits i with
  | zero => omega
  | succ n ih =>
    cases i with
    | zero => simp [le]
    | succ i =>
      rw [le, List.getElem?_cons_succ, ih _ _ (by omega), Nat.div_div_eq_div_mul,
          Nat.pow_succ, Nat.mul_comm 256]

theorem get_expand {file : Image} {i : Nat} (lt : i < fileSize file) :
    (expand file)[i]? = some (byte file i) := by
  induction file generalizing i with
  | nil => simp [fileSize] at lt
  | cons pair file ih =>
    rcases pair with ⟨n,bits⟩
    rw [expand, byte]
    split
    · rename_i hi
      rw [List.getElem?_append_left (by simpa using hi), get_le _ _ _ hi]
      split
      · subst bits; simp
      · rfl
    · rw [List.getElem?_append_right (by rw [le_length]; omega), le_length]
      rw [fileSize] at lt
      exact ih (by omega)

theorem slice_expand {file : Image} {p n : Nat} {bs : Bytes}
    (ok : slice file p n = some bs) :
    ((expand file).drop p).take n = bs := by
  obtain ⟨fit, len, bytes⟩ := slice_exact ok
  apply List.ext_getElem?
  intro i
  by_cases hi : i < n
  · rw [bytes i hi, List.getElem?_take_of_lt hi, List.getElem?_drop]
    exact get_expand (by omega)
  · rw [List.getElem?_eq_none_iff.mpr (by simp; omega),
        List.getElem?_eq_none_iff.mpr (by omega)]

private theorem unLE_last (xs : Bytes) (x : UInt8) :
    unLE (xs ++ [x]) = unLE xs + 256^xs.length * x.toNat := by
  induction xs with
  | nil => simp [unLE]
  | cons a xs ih =>
    rw [List.cons_append, unLE, ih, unLE, List.length_cons, Nat.pow_succ',
        Nat.mul_add, Nat.mul_assoc, Nat.add_assoc]

/-- ELF integer reads agree with the little-endian interpretation of the
same bytes a loader sees. No truncated value is interpreted as a header. -/
theorem word_expand {file : Image} {p n : Nat} (fit : p + n ≤ fileSize file) :
    word file p n = unLE (((expand file).drop p).take n) := by
  have eq : slice file p n = some ((List.range n).map fun i => byte file (p+i)) :=
    ite_eq_left fit
  rw [slice_expand eq]
  clear eq fit
  induction n with
  | zero => rfl
  | succ n ih =>
    rw [word, ih, List.range_succ, List.map_append, List.map_singleton, unLE_last,
        List.length_map, List.length_range]

/-- Symbol and section are resolved independently of the segment's file
position. Every indexed instruction byte comes from both interpretations. -/
structure Mapped (file : Image) (sym : Symbol) (sec : Section) (seg : Load) (bs : Bytes) : Prop where
  function : sym.info % 16 = 2
  nonempty : 0 < sym.len
  progbits : sec.kind = 1
  allocExec : sec.flags = 6
  rx : seg.flags = 5
  inSegment : seg.base ≤ sym.va ∧ sym.va + sym.len ≤ seg.base + seg.filesz
  fileBacked : seg.filesz ≤ seg.memsz ∧ seg.offset + seg.filesz ≤ fileSize file
  noWrap : sym.va + sym.len ≤ 2^64
  inSection : sec.addr ≤ sym.va ∧ sym.va + sym.len ≤ sec.addr + sec.size
  sameOffset : seg.position sym.va = sec.position sym.va
  size : bs.length = sym.len
  exactSlice : ((expand file).drop (sec.position sym.va)).take sym.len = bs
  bytes : ∀ i, i < sym.len →
    seg.position (sym.va + i) = sec.position (sym.va + i) ∧
    seg.position (sym.va + i) < fileSize file ∧
    (expand file)[seg.position (sym.va + i)]? = bs[i]?

theorem checked_mapped {file : Image} {sym : Symbol} {sec : Section} {seg : Load} {bs : Bytes}
    (ok : checked file sym sec seg = some bs) : Mapped file sym sec seg bs := by
  unfold checked at ok
  split at ok
  · rename_i h
    obtain ⟨pos, fn, code, ax, _, loS, hiS, rx, files, fit, hi, loV, hiV, same⟩ := h
    obtain ⟨endPos, len, values⟩ := slice_exact ok
    refine ⟨fn, pos, code, ax, rx, ⟨loV, hiV⟩, ⟨files, fit⟩, by omega, ⟨loS, hiS⟩,
            same, len, ?_, ?_⟩
    · rw [← same]
      exact slice_expand ok
    · intro i hi'
      have idx : seg.position (sym.va+i) = seg.position sym.va + i := by
        unfold Load.position
        omega
      have idx' : sec.position (sym.va+i) = sec.position sym.va + i := by
        unfold Section.position
        omega
      rw [idx, idx', ← same, values i hi']
      exact ⟨rfl, by omega, get_expand (by omega)⟩
  · contradiction

theorem fetch_mapped {arch : Arch} {file : Image} {name : String} {bs : Bytes}
    (ok : fetch arch file name = some bs) :
    ∃ h loads sym seg, header arch file = some h ∧ loadTable arch file h = some loads ∧
      symbol file h name = some sym ∧ aligned arch sym = true ∧
      loads.filter (fun s => s.contains sym.va sym.len) = [seg] ∧
      Mapped file sym (sectionAt file h sym.shndx) seg bs := by
  unfold fetch at ok
  split at ok
  · contradiction
  · rename_i h hh
    split at ok
    · rename_i loads sym hl hs
      split at ok
      · rename_i ha
        split at ok
        · rename_i seg selected
          exact ⟨h, loads, sym, seg, hh, hl, hs, ha, selected, checked_mapped ok⟩
        · contradiction
      · contradiction
    · contradiction

theorem rejects_zero_fill {file : Image} {sym : Symbol} {sec : Section} {seg : Load}
    (unbacked : seg.base + seg.filesz < sym.va + sym.len) : checked file sym sec seg = none := by
  cases h : checked file sym sec seg with
  | none => rfl
  | some _ => exact (Nat.not_lt_of_le (checked_mapped h).inSegment.2 unbacked).elim

theorem rejects_offset_conflict {file : Image} {sym : Symbol} {sec : Section} {seg : Load}
    (conflict : seg.position sym.va ≠ sec.position sym.va) : checked file sym sec seg = none := by
  cases h : checked file sym sec seg with
  | none => rfl
  | some _ => exact (conflict (checked_mapped h).sameOffset).elim

theorem rejects_non_rx {file : Image} {sym : Symbol} {sec : Section} {seg : Load}
    (badPerms : seg.flags ≠ 5) : checked file sym sec seg = none := by
  cases h : checked file sym sec seg with
  | none => rfl
  | some _ => exact (badPerms (checked_mapped h).rx).elim

example : canonical [(2, 0x10000)] = false := rfl
example : slice [(1, 0x48), (2, 0xf889), (1, 0xc3)] 1 3 = some [0x89, 0xf8, 0xc3] := by decide
example : slice [(1, 0x48), (2, 0xf889)] 1 3 = none := by decide
example : fetch .aarch64 [(7, 0x010102464c457f)] "entry" = none := by decide

/-- Concrete header fields, including the bounds needed to read every
program and section record. Extended table counts are unsupported. -/
structure Format64 (arch : Arch) (file : Image) (h : Header) : Prop where
  packed : canonical file = true
  size : 64 ≤ fileSize file ∧ fileSize file < 2^64
  magic : word file 0 4 = 0x464c457f
  ident : word file 4 3 = 0x010102
  executable : word file 16 2 = 2
  machine : word file 18 2 = machineId arch
  version : word file 20 4 = 1
  widths : word file 52 2 = 64 ∧ word file 54 2 = 56 ∧ word file 58 2 = 64
  fields : h = ⟨word file 24 8, word file 32 8, word file 56 2, word file 40 8, word file 60 2⟩
  programs : ∀ i, i < h.segments → h.programs + 56*i + 56 ≤ fileSize file
  sections : ∀ i, i < h.count → h.sections + 64*i + 64 ≤ fileSize file

theorem header_format {arch : Arch} {file : Image} {h : Header}
    (ok : header arch file = some h) : Format64 arch file h := by
  simp only [header, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at ok
  split at ok <;> try contradiction
  rename_i checked
  obtain ⟨⟨⟨⟨⟨size, id⟩, widths⟩, _⟩, programs⟩, sections⟩ := checked
  cases ok
  refine ⟨size.1.1, ⟨size.1.2, size.2⟩, id.1.1.1.1, id.1.1.1.2, id.1.1.2, id.1.2, id.2,
          ⟨widths.1.1, widths.1.2, widths.2⟩, rfl, ?_, ?_⟩
  · intro i hi
    dsimp only at hi ⊢
    omega
  · intro i hi
    dsimp only at hi ⊢
    omega

theorem fetch_unique_arch {a b : Arch} {file : Image} {name name' : String} {bs bs' : Bytes}
    (x : fetch a file name = some bs) (y : fetch b file name' = some bs') : a = b := by
  obtain ⟨_, _, _, _, hx, _⟩ := fetch_mapped x
  obtain ⟨_, _, _, _, hy, _⟩ := fetch_mapped y
  have eq := (header_format hx).machine.symm.trans (header_format hy).machine
  cases a <;> cases b <;> first | rfl | contradiction

/-- Evidence for a concrete PT_LOAD command in the supplied file rather
than an externally assumed segment layout. -/
theorem load_source {arch : Arch} {file : Image} {h : Header} {loads : List Load} {seg : Load}
    (ok : loadTable arch file h = some loads) (member : seg ∈ loads) :
    ∃ i, i < h.segments ∧ programType file h i = 1 ∧ seg = loadAt file h i ∧
      seg.valid (fileSize file) (pageSize arch) = true := by
  simp only [loadTable, Bool.and_eq_true] at ok
  split at ok
  · rename_i good
    cases ok
    have valid := List.all_eq_true.mp good.1.1.2 seg member
    obtain ⟨i, hi, same⟩ := List.mem_map.mp member
    obtain ⟨bound, ty⟩ := List.mem_filter.mp hi
    exact ⟨i, List.mem_range.mp bound, beq_iff_eq.mp ty, same.symm, valid⟩
  · contradiction

structure Named (file : Image) (h : Header) (table : Section) (name : String)
    (s : Symbol) (i : Nat) : Prop where
  size : table.entsize = 24
  index : i < table.size / 24
  fileBound : table.offset + table.size ≤ fileSize file
  read : symbolAt file table i = s
  defined : 0 < s.shndx ∧ s.shndx < h.count
  linked : 0 < table.link ∧ table.link < h.count
  strtab : (sectionAt file h table.link).kind = 3
  strBound : (sectionAt file h table.link).offset + (sectionAt file h table.link).size ≤ fileSize file
  within : nameOffset file table i + (nameBytes name).length ≤ (sectionAt file h table.link).size
  nameRead : ((expand file).drop ((sectionAt file h table.link).offset +
    nameOffset file table i)).take (nameBytes name).length = nameBytes name
  unique : ∀ j, j < table.size / 24 →
    nameOffset file table j + (nameBytes name).length ≤ (sectionAt file h table.link).size →
    slice file ((sectionAt file h table.link).offset + nameOffset file table j)
      (nameBytes name).length = some (nameBytes name) → j = i

theorem find_named {file : Image} {h : Header} {table : Section} {name : String} {s : Symbol}
    (ok : findSymbol file h name table = some s) : ∃ i, Named file h table name s i := by
  simp only [findSymbol] at ok
  split at ok
  · rename_i valid
    split at ok
    · rename_i i hit
      split at ok
      · rename_i flags
        cases ok
        simp only [Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at valid flags
        have foundAt := List.mem_filter.mp (hit.symm ▸ List.mem_singleton_self i)
        simp only [List.mem_range, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at foundAt
        obtain ⟨⟨⟨⟨⟨sz,_⟩, fit⟩, ⟨⟨⟨linkPos, linkLt⟩, strtab⟩, stringsFit⟩⟩, _⟩, _⟩ := valid
        refine ⟨i, sz, foundAt.1, fit, rfl, ⟨flags.1.1.2, flags.1.2⟩, ⟨linkPos, linkLt⟩, strtab,
                stringsFit, foundAt.2.1, slice_expand foundAt.2.2, ?_⟩
        intro j hj hpos hkey
        apply List.mem_singleton.mp
        rw [← hit]
        exact List.mem_filter.mpr ⟨List.mem_range.mpr hj,
          Bool.and_eq_true_iff.mpr ⟨decide_eq_true hpos, beq_iff_eq.mpr hkey⟩⟩
      · contradiction
    · contradiction
  · contradiction

theorem symbol_named {file : Image} {h : Header} {name : String} {s : Symbol}
    (ok : symbol file h name = some s) :
    ∃ t i, t < h.count ∧ (sectionAt file h t).kind = 2 ∧
      Named file h (sectionAt file h t) name s i := by
  unfold symbol at ok
  split at ok
  · rename_i t hit
    obtain ⟨i, found⟩ := find_named ok
    have foundAt := List.mem_filter.mp (hit.symm ▸ List.mem_singleton_self t)
    exact ⟨t, i, List.mem_range.mp foundAt.1, beq_iff_eq.mp foundAt.2, found⟩
  · contradiction

/-- End-to-end file readback. The load command, symbol table, matched
name and executable section can each be recovered from the same input
image. No addresses are supplied by the caller. -/
theorem fetch_origin {arch : Arch} {file : Image} {name : String} {bs : Bytes}
    (ok : fetch arch file name = some bs) :
    ∃ h t i p s,
      Format64 arch file h ∧
      t < h.count ∧ (sectionAt file h t).kind = 2 ∧
      Named file h (sectionAt file h t) name s i ∧
      p < h.segments ∧ programType file h p = 1 ∧
      (loadAt file h p).valid (fileSize file) (pageSize arch) = true ∧
      aligned arch s = true ∧
      Mapped file s (sectionAt file h s.shndx) (loadAt file h p) bs := by
  obtain ⟨h, _, s, seg, head, loads, lookup, align, chosen, map⟩ := fetch_mapped ok
  obtain ⟨t, i, bound, kind, named⟩ := symbol_named lookup
  have member := (List.mem_filter.mp (chosen.symm ▸ List.mem_singleton_self seg)).1
  obtain ⟨p, idx, tag, eq, valid⟩ := load_source loads member
  subst seg
  exact ⟨h, t, i, p, s, header_format head, bound, kind, named, idx, tag, valid, align, map⟩

end Flurry.Neo.Hydrate.ELFRead

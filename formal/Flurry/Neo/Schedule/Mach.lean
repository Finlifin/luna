import Flurry.Neo.Schedule.Pure

/-!
Resource extraction for `mach_ir/src/ddg.fl`. This validator recomputes
inversions from the unmodified block. It does not need a correct latency
model, acyclic reductions, an optimal ready queue or a trusted CSR builder.
The device-specific premise is that instructions certified movable have
the stated footprints. Calls, entry captures, terminators and side effects
are pinned even if the producer incorrectly marks them movable.
-/

namespace Flurry.Neo.Schedule

open Mach

inductive Phase where
  | preRA
  | postRA
  deriving DecidableEq, Repr

inductive Cell where
  | virtual (v : VReg)
  | phys (raw : PReg)
  | slot (n : Nat)
  | frameByte (offset : Int)
  | memory (chain : Nat)
  deriving DecidableEq, Repr

/-- RegTargetConfig masks in `mach_ir/src/ir.fl`. -/
structure Masks where
  gp : Nat
  vec : Nat
  deriving Repr

def masks (arch : TargetArch) (evex : Bool) : Masks :=
  match arch with
  | .x86_64 => ⟨0x0FC7, if evex then 0xFFFFFFFF else 0xFFFF⟩
  | .aarch64 => ⟨0x0003FFFF, 0xFFFF00FF⟩
  | .wasm32 => ⟨0, 0⟩

def bankClobber (base mask : Nat) : List Cell :=
  ((List.range 32).filter (fun k => mask.testBit k)).map (fun k => .phys (base+k))

def callerClobber (m : Masks) : List Cell :=
  bankClobber 0 m.gp ++ bankClobber 32 m.vec ++
    (List.range 8).map (fun k => .phys (64+k))

/-- All virtual register aliases of a fixed assignment see the same
PReg. This index is block-local like vreg_fixed_pf. -/
def fixedBindings (b : Block) : List (VReg × PReg) :=
  b.insts.flatMap fun i => i.operands.filterMap fun o =>
    match o.role with
    | .fixed_use | .fixed_def => some (o.payload, o.aux)
    | _ => none

structure Context where
  phase : Phase
  func : Func
  block : Nat
  fixed : List (VReg × PReg)
  clobber : List Cell
  /-- An instruction without a local semantics proof is a barrier. -/
  movable : Inst → Bool

def context (f : Func) (b : Block) (idx : Nat) (phase : Phase)
    (movable : Inst → Bool) (evex : Bool := false) : Context :=
  ⟨phase, f, idx, fixedBindings b, callerClobber (masks f.arch evex), movable⟩

/-- A zero frame offset denotes an as-yet unplaced slot. Equal symbolic
slots always alias. Byte keys catch partial overlap and slot reuse. -/
def slotKeys (f : Func) (n : Nat) : List Cell :=
  .slot n :: (match f.slots[n]? with
    | none => []
    | some d =>
      if d.offset = 0 then []
      else (List.range (if d.sizeBytes = 0 then 8 else d.sizeBytes)).map
        (fun j => .frameByte (d.offset + Int.ofNat j)))

theorem slotKey_present (f : Func) (n : Nat) : Cell.slot n ∈ slotKeys f n := by
  simp [slotKeys]

theorem frameKey_present {f : Func} {n : Nat} {d : SpillSlot} {j : Nat}
    (e : f.slots[n]? = some d) (live : d.offset ≠ 0)
    (bound : j < (if d.sizeBytes = 0 then 8 else d.sizeBytes)) :
    Cell.frameByte (d.offset + Int.ofNat j) ∈ slotKeys f n := by
  unfold slotKeys
  rw [e]
  apply List.mem_cons.mpr
  right
  simp only [ite_eq_right live]
  exact List.mem_map.mpr ⟨j, List.mem_range.mpr bound, rfl⟩

def assignedKeys (c : Context) (v : VReg) : List Cell :=
  match c.phase with
  | .preRA => c.fixed.filterMap fun p => if p.1 = v then some (.phys p.2) else none
  | .postRA =>
    match c.func.assigned[v]? with
    | some (some (.reg p)) => [.phys p]
    | some (some (.stack n)) => slotKeys c.func n
    | _ => []

def regKeys (c : Context) (o : Operand) : List Cell :=
  .virtual o.payload ::
    ((if o.cls = .flags then [.phys 96] else []) ++
      (o.fixed?.toList.map Cell.phys ++ assignedKeys c o.payload))

def slotOperands (c : Context) (i : Inst) : List Cell :=
  i.operands.flatMap fun o =>
    if o.role = .mem_slot then slotKeys c.func o.payload else []

/-- Chain zero touches all buckets. A collision of two positive sparse
chain numbers introduces a conservative edge, never a lost edge. -/
def chainKeys (n : Nat) : List Cell :=
  if n = 0 then (List.range 64).map Cell.memory
  else [.memory (n % 63 + 1)]

theorem chain_alias_zero (n : Nat) : apart (chainKeys n) (chainKeys 0) = false := by
  have occurrence : ∃ k, k ∈ chainKeys n ∧ k ∈ chainKeys 0 := by
    by_cases he : n = 0
    · subst n
      exact ⟨.memory 0, by simp [chainKeys], by simp [chainKeys]⟩
    · refine ⟨.memory (n % 63 + 1), by simp [chainKeys, he], ?_⟩
      change Cell.memory (n % 63 + 1) ∈ (List.range 64).map Cell.memory
      exact List.mem_map.mpr ⟨n % 63 + 1, List.mem_range.mpr (by omega), rfl⟩
  obtain ⟨k, hx, hy⟩ := occurrence
  cases h : apart (chainKeys n) (chainKeys 0) with
  | false => rfl
  | true => exact False.elim ((apart_iff _ _).mp h k hx hy)

def dataMemory (c : Context) (i : Inst) : List Cell :=
  chainKeys i.memChain ++ slotOperands c i

def uses (c : Context) (i : Inst) : List Cell :=
  (i.operands.filter Operand.isUse).flatMap (regKeys c) ++
  (if i.flags.usesFlags then [.phys 96] else []) ++
  -- A definition of part of a chain preserves its other contents.
  (if i.flags.hasMemRead || i.flags.hasMemWrite then dataMemory c i else [])

def definitions (c : Context) (i : Inst) : List Cell :=
  (i.operands.filter Operand.isDef).flatMap (regKeys c) ++
  (i.operands.filterMap fun o =>
    if o.role = .clobber_preg then some (Cell.phys o.aux) else none) ++
  (if i.flags.defsFlags || i.flags.isMacroFusible || i.flags.isCall then [.phys 96] else []) ++
  (if i.flags.isCall then c.clobber else []) ++
  (if i.flags.hasMemWrite then dataMemory c i else [])

def hasEdits (f : Func) (idx : Nat) : Bool := f.edits.any fun e => e.block == idx

/-- Entry capture copies are protected together with fixed_def rows. A
later ordinary copy in the same block is conservatively pinned too.
A target may also pin a trapping divide, a volatile operation, a bundle,
a rematerialization recipe, or an instruction with hidden scratch writes. -/
def barrier (c : Context) (i : Inst) : Bool :=
  i.flags.isCall || i.flags.hasSideEffect || i.flags.isTerminator ||
  (c.block == c.func.entry &&
    (i.flags.isCopy || i.operands.any (fun o => o.role == .fixed_def))) ||
  !c.movable i

def footprint (c : Context) (i : Inst) : Footprint Cell :=
  ⟨uses c i, definitions c i, barrier c i⟩

def allowed (c : Context) (a b : Inst) : Bool :=
  mayPass regFlow a b && mayPass (footprint c) a b

theorem no_cross {c : Context} {a b : Inst} (h : allowed c a b = true) :
    barrier c a = false ∧ barrier c b = false :=
  (independent_spec (a := footprint c a) (b := footprint c b)
    (Bool.and_eq_true_iff.mp h).2).1

theorem no_call_cross {c : Context} {a b : Inst} (h : allowed c a b = true) :
    a.flags.isCall = false ∧ b.flags.isCall = false := by
  have noCall : ∀ i, barrier c i = false → i.flags.isCall = false := by
    intro i e
    cases hc : i.flags.isCall with
    | false => rfl
    | true => simp [barrier, hc] at e
  exact ⟨noCall a (no_cross h).1, noCall b (no_cross h).2⟩

theorem no_conflict {c : Context} {a b : Inst} (h : allowed c a b = true) :
    (∀ k, k ∈ definitions c a → k ∉ uses c b) ∧
    (∀ k, k ∈ uses c a → k ∉ definitions c b) ∧
    (∀ k, k ∈ definitions c a → k ∉ definitions c b) := by
  obtain ⟨_, ⟨raw, war⟩, waw⟩ := independent_spec
    (a := footprint c a) (b := footprint c b) (Bool.and_eq_true_iff.mp h).2
  exact ⟨(apart_iff _ _).mp raw, (apart_iff _ _).mp war, (apart_iff _ _).mp waw⟩

/-- Blocks carrying position-indexed spill/reload edits retain their
original instruction list in native schedule_post_ra. The same fallback
is safe for a malformed pre-RA input that already has edits. -/
def schedule (c : Context) (b : Block) (candidate : List Inst) : Block :=
  if hasEdits c.func c.block then b
  else { b with insts := applyChecked (allowed c) b.insts candidate }

theorem edge_interface (c : Context) (b : Block) (candidate : List Inst) :
    (schedule c b candidate).succs = b.succs ∧
    (schedule c b candidate).params = b.params ∧
    (schedule c b candidate).preds = b.preds := by
  unfold schedule
  split <;> exact ⟨rfl, rfl, rfl⟩

theorem schedule_checked (c : Context) (b : Block) (candidate : List Inst) :
    check (allowed c) b.insts (schedule c b candidate).insts = true := by
  unfold schedule applyChecked
  split
  · exact check_refl _ _
  · split
    · assumption
    · exact check_refl _ _

theorem order_is_permutation (c : Context) (b : Block) (candidate : List Inst) :
    b.insts.Perm (schedule c b candidate).insts :=
  check_perm (schedule_checked c b candidate)

theorem ordered_barriers (c : Context) (b : Block) (candidate : List Inst) :
    b.insts.filter (barrier c) = (schedule c b candidate).insts.filter (barrier c) :=
  check_filter (pass := allowed c) (barrier c) (fun a d h => Or.inl (no_cross (a := a) (b := d) h).1) (schedule_checked c b candidate)

theorem schedule_pure (c : Context) (b : Block) (candidate : List Inst) (r : RegFile) :
    run (pureStep c.func) b.insts (some r) =
    run (pureStep c.func) (schedule c b candidate).insts (some r) := by
  have comm : Commutes (allowed c) (pureStep c.func) :=
    fun a d h => pure_commutes c.func a d (Bool.and_eq_true_iff.mp h).1
  exact (check_spec comm (schedule_checked c b candidate)).2 _

theorem schedule_sound {σ α : Type} {view : σ → Cell → α} {step : Inst → σ → σ}
    (c : Context) (b : Block) (candidate : List Inst) (sep : Separates view)
    (locality : ∀ i, barrier c i = false → Local view (step i) (footprint c i)) (s : σ) :
    run step b.insts s = run step (schedule c b candidate).insts s := by
  have comm : Commutes (allowed c) step :=
    fun a d h => local_commutes (fp := footprint c) sep locality a d (Bool.and_eq_true_iff.mp h).2
  exact (check_spec comm (schedule_checked c b candidate)).2 s

theorem schedule_transfer {α : Type} (c : Context) (b : Block) (candidate : List Inst)
    (eval : Inst → List α → Cell → α) (opaqueStep : Inst → Bank Cell α → Bank Cell α)
    (s : Bank Cell α) :
    run (dispatch (footprint c) eval opaqueStep) b.insts s =
    run (dispatch (footprint c) eval opaqueStep) (schedule c b candidate).insts s := by
  have comm : Commutes (allowed c) (dispatch (footprint c) eval opaqueStep) :=
    fun a d h => dispatch_commutes (footprint c) eval opaqueStep a d (Bool.and_eq_true_iff.mp h).2
  exact (check_spec comm (schedule_checked c b candidate)).2 s

end Flurry.Neo.Schedule

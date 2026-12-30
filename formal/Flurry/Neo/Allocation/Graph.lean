import Flurry.Neo.Allocation.Constraints

/-! A finite inductive invariant at every program point. Each predecessor
    proves the same equations at the successor, including backedges. No
    reachability assumption, guessed iteration bound or unvisited value
    can erase a missing definition at a join. -/
namespace Flurry.Neo.Allocation
open Mach

abbrev Point := Nat × Nat
abbrev Certificate := List (List Facts)

def factsAt (cert : Certificate) (p : Point) : Facts :=
  ((cert[p.1]?.getD [])[p.2]?).getD []

/-- This total projection is only used after rowsOK establishes assignment.
    The invalid register is outside every target bank. -/
def binding (f : Func) (v : Nat) : Nat × PhysLoc :=
  (canon f v, (home f v).getD (.reg 255))

theorem assigned_binding {f : Func} {cfg : Config} {v : Nat}
    (hv : validVReg f cfg v = true) : home f v = some (binding f v).2 := by
  cases h : home f v with
  | none =>
    cases e : f.classes[v]? <;> simp [validVReg, e, h] at hv
  | some l => simp [binding, h]

def bindingFact (f : Func) (v : Nat) : Key × Key :=
  let p := binding f v
  (.v p.1, place p.2)

def savedFacts (f : Func) : Facts :=
  (calleeRegs f).map (fun p => (.loc (.reg p), .entry p))

def entryFacts (f : Func) : Facts :=
  ((f.blocks[f.entry]?.map Block.params).getD []).map (bindingFact f) ++ savedFacts f

def entryPoint (f : Func) : Point := (f.entry, 0)

def editsAt (f : Func) (p : Point) (before : Bool) : List Move :=
  f.edits.filterMap fun e =>
    if e.block == p.1 && e.pos == p.2 && e.beforeInst == before then
      some (e.src,e.dst)
    else none

def copiesAt (f : Func) (b slot target : Nat) : List Move :=
  f.copies.filterMap fun m =>
    if m.fromBlock == b && m.succPos == slot && m.toBlock == target then
      some (m.src,m.dst)
    else none

theorem copiesAt_member {f : Func} {b slot target : Nat} {m : Move}
    (h : m ∈ copiesAt f b slot target) :
    ∃ e ∈ f.copies, e.fromBlock = b ∧ e.succPos = slot ∧ e.toBlock = target ∧
      (e.src,e.dst) = m := by
  obtain ⟨e, he, hk⟩ := List.mem_filterMap.mp h
  refine ⟨e, he, ?_⟩
  split at hk
  · rename_i hc
    simp at hc
    exact ⟨hc.1.1, hc.1.2, hc.2, Option.some.inj hk⟩
  · contradiction

inductive Action where
  | instruction (i : Inst)
  | jump (slot : Nat) (e : Edge)
  deriving Repr

structure Arc where
  src : Point
  dst : Point
  action : Action
  plan : Transfer
  required : Facts := []
  deriving Repr

def rowArc (f : Func) (cfg : Config) (p : Point) (i : Inst) : Arc :=
  { src := p, dst := (p.1, p.2+1), action := .instruction i
    plan :=
      { pre := editsAt f p true
        uses := i.uses.map (binding f)
        kills := (allRegs.filter (killedWhole f cfg i)).map PhysLoc.reg
        defs := i.defs.map (binding f)
        post := editsAt f p false
        material := i.defs.filterMap fun v =>
          f.rematConst[v]?.join.map fun k => (canon f v,k) } }

def edgeArc (f : Func) (p : Point) (slot : Nat) (e : Edge) : Arc :=
  let formals := (f.blocks[e.target]?.map Block.params).getD []
  { src := p, dst := (e.target, 0), action := .jump slot e
    plan :=
      { post := copiesAt f p.1 slot e.target
        phi := (formals.zip e.args).map fun q => (canon f q.1,canon f q.2) }
    required := formals.map (bindingFact f) }

def blockArcs (f : Func) (cfg : Config) (idx : Nat) (b : Block) : List Arc :=
  (b.insts.zipIdx.map fun q => rowArc f cfg (idx,q.2) q.1) ++
  (b.succs.zipIdx.map fun q => edgeArc f (idx,b.insts.length) q.2 q.1)

def arcs (f : Func) (cfg : Config) : List Arc :=
  f.blocks.zipIdx.flatMap fun q => blockArcs f cfg q.2 q.1

def exits (f : Func) : List Point :=
  f.blocks.zipIdx.filterMap fun q =>
    if q.1.succs.isEmpty then some (q.2,q.1.insts.length) else none

def Arc.ok (cert : Certificate) (a : Arc) : Bool :=
  a.plan.check (factsAt cert a.src) (factsAt cert a.dst ++ a.required)

def entails (c d : Facts) : Bool := d.all (fun p => derives c p.1 p.2)

theorem entails_sound {α} {s : File α} {c d : Facts} (h : Models s c)
    (ok : entails c d = true) : Models s d := by
  intro a b hd
  exact derives_sound h (List.all_eq_true.mp ok (a,b) hd)

def validate (f : Func) (cfg : Config) (cert : Certificate) : Bool :=
  rowsOK f cfg &&
  entails (entryFacts f) (factsAt cert (entryPoint f)) &&
  (arcs f cfg).all (Arc.ok cert) &&
  (exits f).all (fun p => !enforceSaves f cfg || entails (factsAt cert p) (savedFacts f))

variable {f : Func} {cfg : Config} {cert : Certificate} {α : Type}

theorem validated_entry (ok : validate f cfg cert = true)
    {s : File α} (h : Models s (entryFacts f)) : Models s (factsAt cert (entryPoint f)) := by
  simp only [validate, Bool.and_eq_true] at ok
  exact entails_sound h ok.1.1.2

theorem validated_arc (ok : validate f cfg cert = true)
    {a : Arc} (ha : a ∈ arcs f cfg) : a.ok cert = true := by
  simp only [validate, Bool.and_eq_true] at ok
  exact List.all_eq_true.mp ok.1.2 a ha

theorem validated_return (ok : validate f cfg cert = true)
    (enabled : enforceSaves f cfg = true) {p : Point} (exit : p ∈ exits f)
    {s : File α} (h : Models s (factsAt cert p))
    {reg : Nat} (saved : reg ∈ calleeRegs f) :
    s (.loc (.reg reg)) = s (.entry reg) := by
  simp only [validate, Bool.and_eq_true] at ok
  have hh := List.all_eq_true.mp ok.2 p exit
  simp only [enabled, Bool.not_true, Bool.false_or] at hh
  exact entails_sound h hh (.loc (.reg reg)) (.entry reg)
    (List.mem_map.mpr ⟨reg, saved, rfl⟩)

theorem validated_step (ok : validate f cfg cert = true)
    {a : Arc} (ha : a ∈ arcs f cfg) {s : File α} (h : Models s (factsAt cert a.src))
    {r : Results α} (vr : r.Valid s a.plan) :
    a.plan.vread s = a.plan.pread s ∧
    Models (a.plan.exec s r) (factsAt cert a.dst) ∧
    Models (a.plan.exec s r) a.required := by
  have check := validated_arc ok ha
  unfold Arc.ok at check
  have both := Transfer.preserves h check vr
  exact ⟨Transfer.reads h check,
    fun k l hkl => both k l (List.mem_append.mpr (.inl hkl)),
    fun k l hkl => both k l (List.mem_append.mpr (.inr hkl))⟩

theorem successor_homes (ok : validate f cfg cert = true)
    {p : Point} {slot : Nat} {e : Edge} {b : Block}
    (arc : edgeArc f p slot e ∈ arcs f cfg) (dest : f.blocks[e.target]? = some b)
    {s : File α} (h : Models s (factsAt cert p)) (r : Results α)
    {v : Nat} (hv : v ∈ b.params) :
    let out := (edgeArc f p slot e).plan.exec s r
    out (.v (canon f v)) = out (place (binding f v).2) := by
  have vr : r.Valid s (edgeArc f p slot e).plan := by
    intro x y hm
    simp [edgeArc] at hm
  have hs := (validated_step ok arc h vr).2.2
  have hm : bindingFact f v ∈ (edgeArc f p slot e).required := by
    simp only [edgeArc, dest, Option.map_some, Option.getD_some]
    exact List.mem_map.mpr ⟨v,hv,rfl⟩
  exact hs (.v (canon f v)) (place (binding f v).2) hm

/-- Observation at the instruction boundary includes the full ordered
    operand list. These theorems apply also to repeated and tied uses. -/
theorem row_inputs (ok : validate f cfg cert = true)
    {p : Point} {i : Inst} (ha : rowArc f cfg p i ∈ arcs f cfg)
    {s : File α} (h : Models s (factsAt cert p)) :
    (i.uses.map fun v => s (.v (canon f v))) =
      (i.uses.map fun v => edits s (editsAt f p true) (place (binding f v).2)) := by
  have check := validated_arc ok ha
  unfold Arc.ok at check
  have he := Transfer.reads h check
  simpa only [Transfer.vread, Transfer.pread, rowArc, List.map_map, Function.comp_def,
    binding] using he

end Flurry.Neo.Allocation

import Flurry.Neo.TPDE.Emit

namespace Flurry.Neo.TPDE

/- Recompute the expressions reaching physical locations independently of
   the allocator metadata. Only observations of the source body's result,
   the ABI result register and the frame footprint enter the certificate. -/
inductive Expr where
  | literal (v : Nat)
  | param (index : Nat)
  | binary (op : Alu) (x y : Expr)
  deriving DecidableEq, Repr

def symbolic : Domain Expr := ⟨.literal, .param, .binary⟩

def Expr.eval {α : Type} (d : Domain α) : Expr → α
  | .literal v => d.lit v
  | .param i => d.arg i
  | .binary a x y => d.bin a (x.eval d) (y.eval d)

def interpret {ι α : Type} (d : Domain α) (m : ι → Option Expr) : ι → Option α :=
  fun k => (m k).map (Expr.eval d)

theorem interpret_put {ι α : Type} [DecidableEq ι] (d : Domain α)
    (m : ι → Option Expr) (i : ι) (x : Option Expr) :
    interpret d (put m i x) = put (interpret d m) i (x.map (Expr.eval d)) := by
  funext j
  by_cases h : j = i <;> simp [interpret, put, h]

theorem interpret_combine {α : Type} (d : Domain α) (a : Alu) (x y : Option Expr) :
    (combine (symbolic.bin a) x y).map (Expr.eval d) =
      combine (d.bin a) (x.map (Expr.eval d)) (y.map (Expr.eval d)) := by
  cases x <;> cases y <;> rfl

theorem interpret_inst {α : Type} (d : Domain α) (m : File Expr) (i : Inst) :
    interpret d (Inst.exec symbolic m i) = Inst.exec d (interpret d m) i := by
  cases i <;> simp only [Inst.exec, interpret_put, interpret_combine] <;> rfl

theorem interpret_code {α : Type} (d : Domain α) (m : File Expr) (code : List Inst) :
    interpret d (execute symbolic m code) = execute d (interpret d m) code := by
  induction code generalizing m with
  | nil => rfl
  | cons i rest ih =>
    simp only [execute, List.foldl_cons] at ih ⊢
    rw [ih, interpret_inst]

theorem interpret_def {α : Type} (d : Domain α) (e : Values Expr) (i : Definition) :
    interpret d (Definition.eval symbolic e i) = Definition.eval d (interpret d e) i := by
  cases i <;> simp only [Definition.eval, interpret_put, interpret_combine] <;> rfl

theorem interpret_defs {α : Type} (d : Domain α) (e : Values Expr) (defs : List Definition) :
    interpret d (defs.foldl (Definition.eval symbolic) e) =
      defs.foldl (Definition.eval d) (interpret d e) := by
  induction defs generalizing e with
  | nil => rfl
  | cons i rest ih => rw [List.foldl_cons, List.foldl_cons, ih, interpret_def]

theorem interpret_args {α : Type} (d : Domain α) (e : Values Expr) (args : List (Flow.Val × Nat)) :
    interpret d (args.foldl (bindArg symbolic) e) =
      args.foldl (bindArg d) (interpret d e) := by
  induction args generalizing e with
  | nil => rfl
  | cons p rest ih =>
    rw [List.foldl_cons, List.foldl_cons, ih]
    simp only [bindArg, interpret_put]
    rfl

theorem interpret_body {α : Type} (d : Domain α) (b : Body) :
    (b.eval symbolic).map (Expr.eval d) = b.eval d := by
  let e : Values Expr := b.args.zipIdx.foldl (bindArg symbolic) (fun _ => none)
  change interpret d (b.defs.foldl (Definition.eval symbolic) e) b.result = _
  rw [interpret_defs]
  unfold e
  rw [interpret_args]
  rfl

def supply {α : Type} (cfg : Config) (d : Domain α) (m : File α) (i : Nat) : File α :=
  put m (cfg.incoming i) (some (d.arg i))

def entry {α : Type} (cfg : Config) (d : Domain α) (arity : Nat) : File α :=
  (List.range arity).foldl (supply cfg d) (fun _ => none)

theorem interpret_supply {α : Type} (cfg : Config) (d : Domain α)
    (m : File Expr) (indices : List Nat) :
    interpret d (indices.foldl (supply cfg symbolic) m) =
      indices.foldl (supply cfg d) (interpret d m) := by
  induction indices generalizing m with
  | nil => rfl
  | cons i rest ih =>
    rw [List.foldl_cons, List.foldl_cons, ih]
    simp only [supply, interpret_put]
    rfl

def target {α : Type} (cfg : Config) (arity : Nat) (p : Product) (d : Domain α) : Option α :=
  execute d (entry cfg d arity) p.code (.reg 0)

theorem interpret_target {α : Type} (cfg : Config) (arity : Nat) (p : Product) (d : Domain α) :
    (target cfg arity p symbolic).map (Expr.eval d) = target cfg arity p d := by
  change interpret d (execute symbolic (entry cfg symbolic arity) p.code) (.reg 0) = _
  rw [interpret_code]
  unfold entry
  rw [interpret_supply]
  rfl

/-- GP register and spill discipline for the body. Saves sit beyond the
    local words. X86 positive offsets may only be read from the incoming
    argument area. An ARM import is restricted to its declared arity. -/
def localWord (cfg : Config) (f : FinalFrame) (off : Int) : Bool :=
  decide (off % 8 = 0) &&
  match cfg.arch with
  | .x86_64 => decide (-(f.subImm : Int) ≤ off ∧ off + 8 ≤ 0)
  | .aarch64 => decide (16 ≤ off ∧ off + 8 ≤ (f.total : Int) - f.saved)

def incomingWord (cfg : Config) (arity : Nat) (off : Int) : Bool :=
  cfg.arch == .x86_64 && decide (off % 8 = 0 ∧ 16 ≤ off ∧
    off + 8 ≤ 16 + 8 * (Int.ofNat (arity - cfg.paramRegs.length)))

def Inst.legal (cfg : Config) (arity : Nat) (p : Product) (i : Inst) : Bool :=
  let masks := cfg.masks .gp
  let src := fun r => decide (r < masks.count) && masks.allocable.testBit r
  let dst := fun r => src r && (!masks.callee.testBit r || p.saves.contains r)
  let x86 := cfg.arch == .x86_64
  match i with
  | .mov r x => dst r && src x
  | .zero32 r => x86 && dst r
  | .mov32 r x => x86 && dst r && decide (x < 2^32)
  | .mov64 r x => dst r && decide (x < 2^64)
  | .load r off => dst r && (localWord cfg p.frame off || incomingWord cfg arity off)
  | .store off r => src r && localWord cfg p.frame off
  | .importWord off j =>
    !x86 && localWord cfg p.frame off && decide (cfg.paramRegs.length + j < arity)
  | .rr _ r x => x86 && dst r && src x
  | .ri a r lo => x86 && dst r && a != .mul && decide (lo < 2^32)
  | .imul r x lo => x86 && dst r && src x && decide (lo < 2^32)
  | .rrr _ r x y => !x86 && dst r && src x && src y

def Inst.sources : Inst → List Place
  | .mov _ r | .store _ r | .imul _ r _ => [.reg r]
  | .load _ off => [.frame off]
  | .importWord _ j => [.incoming j]
  | .rr _ dst r => [.reg dst, .reg r]
  | .ri _ dst _ => [.reg dst]
  | .rrr _ _ lhs rhs => [.reg lhs, .reg rhs]
  | .zero32 _ | .mov32 _ _ | .mov64 _ _ => []

def initialized {α : Type} (d : Domain α) (m : File α) : List Inst → Bool
  | [] => true
  | i :: rest =>
    i.sources.all (fun src => (m src).isSome) && initialized d (Inst.exec d m i) rest

theorem interpret_initialized {α : Type} (d : Domain α) (m : File Expr) (code : List Inst) :
    initialized d (interpret d m) code = initialized symbolic m code := by
  induction code generalizing m with
  | nil => rfl
  | cons i rest ih =>
    rw [initialized, initialized, ← interpret_inst, ih]
    simp [interpret]

theorem initialized_at {α : Type} (d : Domain α) (m : File α) (before : List Inst)
    (i : Inst) (after : List Inst)
    (h : initialized d m (before ++ i :: after) = true) (src : Place) (hs : src ∈ i.sources) :
    (execute d m before src).isSome = true := by
  induction before generalizing m with
  | nil =>
    simp only [List.nil_append, initialized, Bool.and_eq_true] at h
    exact List.all_eq_true.mp h.1 src hs
  | cons j rest ih =>
    simp only [List.cons_append, initialized, Bool.and_eq_true] at h
    exact ih (Inst.exec d m j) h.2

def frameFits (cfg : Config) (f : FinalFrame) : Bool :=
  match cfg.arch with
  | .x86_64 =>
    decide (f.total = 16 + f.payload ∧ f.payload = f.subImm + f.saved)
  | .aarch64 =>
    decide (f.subImm = f.total ∧ ((f.total = 0 ∧ f.saved = 0) ∨ 16 + f.saved ≤ f.total))

def Product.legal (cfg : Config) (arity : Nat) (p : Product) : Bool :=
  let gp := cfg.masks .gp
  initialized symbolic (entry cfg symbolic arity) p.code &&
    frameFits cfg p.frame && p.frame.accepts cfg.maxFrame &&
    decide (p.frame.total % 16 = 0 ∧ p.saves.Nodup ∧ p.frame.saved = 8*p.saves.length) &&
    p.saves.all (fun r => gp.callee.testBit r && gp.allocable.testBit r) &&
    p.code.all (Inst.legal cfg arity p)

/-- Compare independently evaluated expressions. Neither both sides
    undefined nor a read with missing data can establish a result. -/
def validates (cfg : Config) (b : Body) (p : Product) : Bool :=
  p.legal cfg b.args.length &&
  match b.eval symbolic, target cfg b.args.length p symbolic with
  | some x, some y => decide (x = y)
  | _, _ => false

theorem validation_sound {α : Type} (cfg : Config) (b : Body) (p : Product) (d : Domain α)
    (h : validates cfg b p = true) :
    p.legal cfg b.args.length = true ∧
      ∃ v, b.eval d = some v ∧ target cfg b.args.length p d = some v := by
  unfold validates at h
  simp only [Bool.and_eq_true] at h
  obtain ⟨hl, he⟩ := h
  refine ⟨hl, ?_⟩
  cases hs : b.eval symbolic with
  | none => simp [hs] at he
  | some x =>
    cases ht : target cfg b.args.length p symbolic with
    | none => simp [hs, ht] at he
    | some y =>
      simp [hs, ht] at he
      subst y
      refine ⟨x.eval d, ?_, ?_⟩
      · simpa only [hs, Option.map_some] using (interpret_body d b).symm
      · simpa only [ht, Option.map_some] using (interpret_target cfg b.args.length p d).symm

def checked (cfg : Config) (g : Flow.Graph) : Option Product :=
  match project g with
  | none => none
  | some b =>
    match emitBody cfg g b with
    | none => none
    | some p => if validates cfg b p then some p else none

theorem checked_correct (cfg : Config) (g : Flow.Graph) (p : Product)
    (h : checked cfg g = some p) :
    compile cfg g = some p ∧
    ∃ b, project g = some b ∧ p.legal cfg b.args.length = true ∧
      ∀ args, ∃ v, b.eval (concrete args) = some v ∧
        target cfg b.args.length p (concrete args) = some v := by
  cases hp : project g with
  | none => simp [checked, hp] at h
  | some b =>
    cases he : emitBody cfg g b with
    | none => simp [checked, hp, he] at h
    | some q =>
      by_cases hv : validates cfg b q = true
      · simp [checked, hp, he, hv] at h
        subst q
        exact ⟨by simp [compile, hp, he], b, by simp [hp],
          (validation_sound cfg b p symbolic hv).1,
          fun args => (validation_sound cfg b p (concrete args) hv).2⟩
      · simp [checked, hp, he, hv] at h


theorem Product.no_uninitialized_read {α : Type} (cfg : Config) (arity : Nat)
    (p : Product) (h : p.legal cfg arity = true) (d : Domain α)
    (before : List Inst) (i : Inst) (after : List Inst) (seq : p.code = before ++ i :: after)
    (src : Place) (hs : src ∈ i.sources) :
    (execute d (entry cfg d arity) before src).isSome = true := by
  refine initialized_at d _ before i after ?_ src hs
  rw [← seq]
  have eq : entry cfg d arity = interpret d (entry cfg symbolic arity) := by
    unfold entry
    rw [interpret_supply]
    rfl
  rw [eq, interpret_initialized]
  simp only [legal, Bool.and_eq_true] at h
  exact h.1.1.1.1.1

theorem Product.frame_limit (cfg : Config) (arity limit : Nat)
    (p : Product) (h : p.legal cfg arity = true) (bound : cfg.maxFrame = some limit) :
    p.frame.total ≤ limit := by
  apply FinalFrame.certified
  rw [← bound]
  simp only [legal, Bool.and_eq_true] at h
  exact h.1.1.1.2

end Flurry.Neo.TPDE

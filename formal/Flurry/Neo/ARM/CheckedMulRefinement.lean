import Flurry.Neo.ARM.CheckedMul
import Flurry.Neo.Pipeline.Finite
import Flurry.Neo.Mach.Replay

/-!
Two observations of the same instruction stream. Raw BRK terminates in
abort. An optional source map associates a particular PC with a source
fault. This is an observer of the terminal state, leaving all machine
steps, memory and event traces untouched. The map is external evidence,
not a claim about information available in a host signal handler.
-/
namespace Flurry.Neo.ARM

structure TrapSite where
  pc : Nat
  reason : Fault

def TrapSite.observe (site : TrapSite) (bs : List Nat) (s : State) : Option Exit :=
  match s.done with
  | some (.trapped .abort) =>
    if s.pc = site.pc ∧ fetch bs s.pc = some (.brk 1)
    then some (.trapped site.reason)
    else s.done
  | _ => s.done

def TrapSite.observeMachine (site : TrapSite) (bs : List Nat) (entry : Nat) : Machine State :=
  { machine bs entry with final := fun s e m => site.observe bs s = some e ∧ s.mem = m }

theorem TrapSite.off_site (site : TrapSite) (bs : List Nat) (s : State)
    (outside : s.pc ≠ site.pc ∨ fetch bs s.pc ≠ some (.brk 1)) : site.observe bs s = s.done := by
  have h : ¬(s.pc = site.pc ∧ fetch bs s.pc = some (.brk 1)) := by
    rintro ⟨pc, op⟩
    exact outside.elim (· pc) (· op)
  unfold observe
  split
  · rw [ite_eq_right h]
  · rfl

theorem TrapSite.path {bs : List Nat} {entry : Nat} {s t : State} {a : Trace} (site : TrapSite)
    (p : (machine bs entry).Path s a t) : (site.observeMachine bs entry).Path s a t := by
  induction p with
  | nil => exact .nil _
  | next e _ ih => exact .next e ih

theorem TrapSite.determinate (site : TrapSite) (bs : List Nat) (entry : Nat) :
    (site.observeMachine bs entry).Determinate where
  step l r := step_unique (bytes := bs) (entry := entry) l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1), l.2.symm.trans r.2⟩
  terminal := by
    intro s e h a t final run
    have done : site.observe bs s = some e := final.1
    have halted : s.done ≠ none := by
      intro idle
      simp [TrapSite.observe, idle] at done
    exact cannot_step_after_exit (bytes := bs) (entry := entry) halted run

namespace CheckedMul
open Machine

def site (w : Lower.Width) (sg : Bool) : TrapSite :=
  ⟨4 * ((plan w sg 0 0 1).1.length + 1), .overflow⟩

theorem site_address (w : Lower.Width) (sg : Bool) :
    (site w sg).pc + 4 = 4 * (code w sg 0 0 1).length ∧
    fetch (bytes w sg) (site w sg).pc = some (.brk 1) := by
  let p := (plan w sg 0 0 1).1
  let q := (plan w sg 0 0 1).2
  have frame : code w sg 0 0 1 = p ++ [q.branch, .brk 1] := rfl
  constructor
  · change 4 * (p.length + 1) + 4 = _
    rw [frame, List.length_append]
    simp
    omega
  · change fetch (bytes w sg) (4 * (p.length + 1)) = _
    rw [fetch_index (assembly w sg), frame]
    simp [List.append_assoc]

def allowed (i : Input) : Prop :=
  ∃ x y m, i = input x y m ∧ x < u64 ∧ y < u64

def inRange (w : Lower.Width) (sg : Bool) (i : Input) : Prop :=
  ∃ x y m, i = input x y m ∧ x < u64 ∧ y < u64 ∧ fits w sg (product w sg x y)

def attributed (w : Lower.Width) (sg : Bool) := (site w sg).observeMachine (bytes w sg) 0

theorem observed_return (w : Lower.Width) (sg : Bool) (x y : Nat) (m : Memory)
    (hx : x < u64) (hy : y < u64) :
    (attributed w sg).Returns (input x y m) (outcome w sg x y m .overflow) := by
  obtain ⟨t, ⟨s, init, path⟩, done, mem⟩ := native w sg x y m hx hy
  by_cases good : fits w sg (product w sg x y)
  · refine ⟨t, ⟨s, init, (site w sg).path path⟩, ?_, mem⟩
    change (site w sg).observe (bytes w sg) t = _
    simp only [outcome, ite_eq_left good] at done ⊢
    simp [TrapSite.observe, done]
  · have init' : start 0 (input x y m) = some s := init
    have hx' : x < 2^64 := hx
    have hy' : y < 2^64 := hy
    simp [start, input, argsAt, guard, hx', hy'] at init'
    subst s
    let s₀ : State := {pc := 0, mem := m}
    let a := ((s₀.put 30 retAddr).put 0 x).put 1 y
    have left : a.zr 0 = x := Nat.mod_eq_of_lt hx
    have right : a.zr 1 = y := Nat.mod_eq_of_lt hy
    have free : Free 0 0 1 := by constructor <;> decide
    have space : a.pc + 4 * (code w sg 0 0 1).length < u64 := by
      change 0 + _ < _
      cases w <;> cases sg <;> decide
    obtain ⟨u, segment, facts⟩ := machine_path (head := []) (tail := [.jump .ret 30])
      w sg free a rfl rfl space (left ▸ hx) (right ▸ hy) (assembly w sg)
    rcases facts.result with ⟨ok, _⟩ | ⟨_, stop, trapPC⟩
    · rw [left, right, mach_pure, ite_eq_right good] at ok
      contradiction
    · have isSite : u.pc = (site w sg).pc := by
        change u.pc + 4 = 0 + _ at trapPC
        have addr := (site_address w sg).1
        omega
      refine ⟨u, ⟨a, init, (site w sg).path segment⟩, ?_, facts.memory⟩
      change (site w sg).observe (bytes w sg) u = _
      simp [outcome, good, TrapSite.observe, stop, isSite, (site_address w sg).2]
      rfl

private theorem complete_refines {w : Lower.Width} {sg : Bool} {P : Input → Prop}
    {target : Machine State} (det : target.Determinate)
    (unique : ∀ i s t, target.initial i s → target.initial i t → s = t)
    (domain : ∀ i, P i → allowed i)
    (runs : ∀ x y m, x < u64 → y < u64 → P (input x y m) →
      target.Returns (input x y m) (outcome w sg x y m .overflow)) :
    ((Mach.machine (leaf w sg)).onInputs P).Refines (target.onInputs P) := by
  apply (det.restrict P).refine_of_complete
  · rintro i ⟨_, h, _⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := domain i h
    obtain ⟨_, ⟨s, init, _⟩, _⟩ := runs x y m hx hy h
    exact ⟨s,h,init⟩
  · rintro i s ⟨h, init⟩
    obtain ⟨x,y,m,rfl,hx,hy⟩ := domain i h
    obtain ⟨u, ⟨t, start, path⟩, done⟩ := runs x y m hx hy h
    have same := unique _ _ _ init start
    subst t
    exact ⟨_, (restricted_return _ _ _).mpr ⟨h, allocated w sg x y m hx hy⟩, u,
      (restricted_path _).mpr path, done⟩

theorem site_refines (w : Lower.Width) (sg : Bool) {bs : List Nat}
    (emitted : emitLeaf (leaf w sg) = some bs) :
    ((Mach.machine (leaf w sg)).onInputs allowed).Refines
      (((site w sg).observeMachine bs 0).onInputs allowed) := by
  have same := Option.some.inj (emitted.symm.trans (emitted_leaf w sg))
  subst bs
  apply complete_refines ((site w sg).determinate _ _) _ (fun _ h => h)
  · exact fun x y m hx hy _ => observed_return w sg x y m hx hy
  · exact fun _ _ _ init start => Option.some.inj (init.symm.trans start)

private theorem arm_det (bs : List Nat) : (machine bs 0).Determinate where
  step l r := step_unique l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1), l.2.symm.trans r.2⟩
  terminal fin step := cannot_step_after_exit (by rw [fin.1]; simp) step

private theorem mach_det (f : Mach.Func) : (Mach.machine f).Determinate where
  step l r := Mach.deterministic l r
  exit l r := Mach.final_unique l r
  terminal fin step := Mach.final_no_step fin _ step

private theorem inputs_eq {x y a b : Nat} {m n : Memory} (same : input x y m = input a b n) :
    x = a ∧ y = b ∧ m = n := by
  cases same
  exact ⟨rfl,rfl,rfl⟩

/-- A sharp domain bound for unannotated bytes. The forward direction
uses the terminal outcome of the actual BRK step to rule out every
overflowing pair, even in a domain containing other successful runs. -/
theorem raw_refines_iff (w : Lower.Width) (sg : Bool) {bs : List Nat}
    (emitted : emitLeaf (leaf w sg) = some bs) (P : Input → Prop)
    (domain : ∀ i, P i → allowed i) :
    ((Mach.machine (leaf w sg)).onInputs P).Refines ((machine bs 0).onInputs P) ↔
      ∀ i, P i → inRange w sg i := by
  have same := Option.some.inj (emitted.symm.trans (emitted_leaf w sg))
  subst bs
  constructor
  · intro proof i h
    obtain ⟨x,y,m,rfl,hx,hy⟩ := domain i h
    refine ⟨x,y,m,rfl,hx,hy,?_⟩
    have compiled := native w sg x y m hx hy
    have source := proof.termination _ _ ((restricted_return _ _ _).mpr ⟨h, compiled⟩)
    obtain ⟨t, ⟨s, init, path⟩, done⟩ := ((restricted_return _ _ _).mp source).2
    obtain ⟨u, ⟨a, first, segment⟩, stop⟩ := allocated w sg x y m hx hy
    have eq : s = a := Option.some.inj (init.symm.trans first)
    subst a
    have agree : outcome w sg x y m .abort = outcome w sg x y m .overflow :=
      (mach_det _).unique (s := s) ⟨t,path,done⟩ ⟨u,segment,stop⟩
    by_cases safe : fits w sg (product w sg x y)
    · exact safe
    · simp [outcome, safe] at agree
  · intro safe
    apply complete_refines (arm_det _) _ domain
    · intro x y m hx hy h
      obtain ⟨a,b,n,eq,_,_,good⟩ := safe _ h
      obtain ⟨rfl,rfl,rfl⟩ := inputs_eq eq
      simpa only [outcome, ite_eq_left good] using native w sg x y m hx hy
    · exact fun _ _ _ init start => Option.some.inj (init.symm.trans start)

theorem raw_refines (w : Lower.Width) (sg : Bool) {bs : List Nat}
    (emitted : emitLeaf (leaf w sg) = some bs) :
    ((Mach.machine (leaf w sg)).onInputs (inRange w sg)).Refines
      ((machine bs 0).onInputs (inRange w sg)) := by
  have domain : ∀ i, inRange w sg i → allowed i := by
    rintro _ ⟨x,y,m,rfl,hx,hy,_⟩
    exact ⟨x,y,m,rfl,hx,hy⟩
  exact (raw_refines_iff w sg emitted _ domain).mpr (fun _ h => h)

end CheckedMul
end Flurry.Neo.ARM

import Flurry.Neo.Mach.State
import Flurry.Neo.Schedule.Validate

namespace Flurry.Neo.Schedule
open Mach

/-!
The pure execution fragment lifted to full states. A register containing
a pointer also carries its storage instance, generation and offset.
Commuting the integer evaluator alone cannot establish this result.
-/

theorem origin_inputs {xs ys : List VReg} {u v : Nat → Option Ptr}
    (disjoint : apart xs ys = true) (unchanged : ∀ x, x ∉ ys → u x = v x) :
    xs.filterMap u = xs.filterMap v := by
  induction xs with
  | nil => rfl
  | cons x rest ih =>
    have fresh := (apart_iff _ _).mp disjoint x (by simp)
    have tail : apart rest ys = true :=
      (apart_iff _ _).mpr (fun z hz => (apart_iff _ _).mp disjoint z (by simp [hz]))
    simp only [List.filterMap_cons, unchanged x fresh, ih tail]

theorem derived_stable {a b : Inst} {r r' t : RegFile} {k : Nat} (s : State)
    (indep : apart a.uses b.defs = true) (same : t k = r k) :
    derivedOrigin (pureNext s b r') a t k = derivedOrigin s a r k := by
  have capture : a.uses.filterMap (pureNext s b r').origins = a.uses.filterMap s.origins := by
    apply origin_inputs indep
    intro x hx
    simp [pureNext, hx]
  unfold derivedOrigin
  rw [capture, same]

theorem origin_commutation {f : Func} {a b : Inst} {ra rb t : RegFile} (s : State)
    (safe : independent (regFlow a) (regFlow b) = true)
    (ab : runPure f b ra = some t) (ba : runPure f a rb = some t) :
    (pureNext (pureNext s a ra) b t).origins =
      (pureNext (pureNext s b rb) a t).origins := by
  obtain ⟨_, ⟨raw, war⟩, waw⟩ := independent_spec safe
  funext k
  by_cases ha : k ∈ a.defs
  · have hb : k ∉ b.defs := (apart_iff _ _).mp waw k ha
    have ht := runPure_frame ab hb
    have e := derived_stable (a := a) (b := b) (r' := rb) s war ht
    change (if k ∈ b.defs then _ else (pureNext s a ra).origins k) =
      (if k ∈ a.defs then derivedOrigin (pureNext s b rb) a t k else _)
    rw [ite_eq_right hb, ite_eq_left ha, e]
    simp [pureNext, ha]
  · by_cases hb : k ∈ b.defs
    · have ht := runPure_frame ba ha
      have e := derived_stable (a := b) (b := a) (r' := ra) s (apart_flip raw) ht
      change (if k ∈ b.defs then derivedOrigin (pureNext s a ra) b t k else _) =
        (if k ∈ a.defs then _ else (pureNext s b rb).origins k)
      rw [ite_eq_left hb, ite_eq_right ha, e]
      simp [pureNext, hb]
    · simp [pureNext, ha, hb]

theorem state_diamond {f : Func} {a b : Inst} {ra rb t : RegFile} (s : State)
    (safe : independent (regFlow a) (regFlow b) = true)
    (ab : runPure f b ra = some t) (ba : runPure f a rb = some t) :
    pureNext (pureNext s a ra) b t = pureNext (pureNext s b rb) a t := by
  have eq := origin_commutation s safe ab ba
  have hf : (pureNext (pureNext s a ra) b t).flags =
      (pureNext (pureNext s b rb) a t).flags := by
    cases ha : a.flags.defsFlags <;> cases hb : b.flags.defsFlags <;>
      simp [pureNext, ha, hb]
  let after := fun (origins : Nat → Option Ptr) (flags : Option Flags) =>
    { s with pos := s.pos + 2, regs := t, origins, flags }
  let left := pureNext (pureNext s a ra) b t
  let right := pureNext (pureNext s b rb) a t
  change after left.origins left.flags = after right.origins right.flags
  rw [eq, hf]

def stateStep (f : Func) (i : Inst) : Option State → Option State
  | none => none
  | some s => (runPure f i s.regs).map (pureNext s i)

theorem state_swap_some {f : Func} {a b : Inst} {s : Option State} {u : State}
    (safe : independent (regFlow a) (regFlow b) = true)
    (ok : stateStep f b (stateStep f a s) = some u) :
    stateStep f a (stateStep f b s) = some u := by
  cases s with
  | none => simp [stateStep] at ok
  | some start =>
    cases ea : runPure f a start.regs with
    | none => simp [stateStep, ea] at ok
    | some ra =>
      rw [stateStep, ea] at ok
      change (runPure f b ra).map (pureNext (pureNext start a ra) b) = some u at ok
      cases eb : runPure f b ra with
      | none => simp [eb] at ok
      | some t =>
        rw [eb] at ok
        change some (pureNext (pureNext start a ra) b t) = some u at ok
        cases ok
        obtain ⟨rb, er, el⟩ := pure_diamond safe ea eb
        rw [stateStep, er]
        change (runPure f a rb).map (pureNext (pureNext start b rb) a) =
          some (pureNext (pureNext start a ra) b t)
        rw [el, Option.map_some, state_diamond start safe eb el]

theorem state_commutes (f : Func) : Commutes (mayPass regFlow) (stateStep f) := by
  intro a b h r
  cases left : stateStep f b (stateStep f a r) with
  | some t => exact (state_swap_some h left).symm
  | none =>
    cases right : stateStep f a (stateStep f b r) with
    | none => rfl
    | some t =>
      have contra := state_swap_some (independent_symm (a := regFlow a) (b := regFlow b) h) right
      rw [left] at contra
      contradiction

theorem state_replay (c : Context) (b : Block) (candidate : List Inst) (s : State) :
    run (stateStep c.func) b.insts (some s) =
    run (stateStep c.func) (schedule c b candidate).insts (some s) := by
  have comm : Commutes (allowed c) (stateStep c.func) :=
    fun a d h => state_commutes c.func a d (Bool.and_eq_true_iff.mp h).1
  exact (check_spec comm (schedule_checked c b candidate)).2 _

end Flurry.Neo.Schedule

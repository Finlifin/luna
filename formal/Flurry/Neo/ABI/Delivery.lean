import Flurry.Neo.ABI.Classify
import Flurry.Neo.ABI.Rows

/-! Physical port assignment and call-frame transfer. Argument cells hold
decoded values or pieces. Stack offsets are relative to the outgoing argument
area, before the callee adds its frame-record displacement. -/
namespace Flurry.Neo.ABI

def fromHost (arch : Arch) (darwin : Bool) : Platform :=
  match arch with
  | .x86_64 => .sysv64
  | .aarch64 => if darwin then .darwin else .aapcs64

def gpBank (rs : List Nat) (first count : Nat) : Option (List Location) :=
  if first + count ≤ rs.length then
    some (((rs.drop first).take count).map Location.gp)
  else none

def fpBank (limit first count : Nat) : Option (List Location) :=
  if first + count ≤ limit then
    some ((List.range' first count).map Location.fp)
  else none

def mixedPair (rs : List Nat) (limit g f : Nat) (lowFP : Bool) : Option (List Location) := do
  let r ← rs[g]?
  guard (f < limit)
  return if lowFP then [.fp f, .gp r] else [.gp r, .fp f]

def ParamMode.locations (r : RegSpec) : ParamMode → Option (List Location)
  | .ignore => some []
  | .gp first count => gpBank r.gpArgs first count
  | .fp _ first count => fpBank r.fpArgs first count
  | .mixed low g f => mixedPair r.gpArgs r.fpArgs g f low
  | .callerCopy (some g) _ _ _ => gpBank r.gpArgs g 1
  | .callerCopy none off _ _ | .stack off _ _ | .byval off _ _ => some [.stack off]

def ResultMode.inbound : ResultMode → List Location
  | .sret reg _ _ _ _ => [.gp reg]
  | _ => []

def ResultMode.outbound (r : RegSpec) : ResultMode → Option (List Location)
  | .ignore => some []
  | .gp n => gpBank r.gpRets 0 n
  | .fp _ n => fpBank r.fpRets 0 n
  | .mixed low => mixedPair r.gpRets r.fpRets 0 0 low
  | .sret _ _ _ _ true => gpBank r.gpRets 0 1
  | .sret _ _ _ _ false => some []

structure Ports where
  hidden : List Location
  arguments : List (List Location)
  results : List Location
  stackBytes : Nat
  deriving Repr, DecidableEq

def Ports.inputs (p : Ports) : List Location := p.hidden ++ p.arguments.flatten

def Plan.ports (p : Plan) (r : RegSpec) : Option Ports := do
  let args ← p.args.mapM (ParamMode.locations r)
  let outs ← p.result.outbound r
  return ⟨p.result.inbound, args, outs, p.stackBytes⟩

/-- A caller-copy mode transports an address. Allocating that address,
populating its pointee, and releasing it occur outside the port transfer. -/
def ParamMode.stackRange : ParamMode → Option (Nat × Nat)
  | .callerCopy none off _ _ => some (off, off + 8)
  | .stack off n _ | .byval off n _ => some (off, off + n)
  | _ => none

def stackOrdered (limit cursor : Nat) : List ParamMode → Bool
  | [] => decide (cursor ≤ limit)
  | arg :: rest =>
    match arg.stackRange with
    | none => stackOrdered limit cursor rest
    | some (base, stop) =>
      decide (cursor ≤ base ∧ base < stop) && stackOrdered limit stop rest

def safePorts (p : Plan) (r : RegSpec) : Option Ports :=
  match p.ports r with
  | none => none
  | some ports =>
    if ports.inputs.Nodup ∧ ports.results.Nodup ∧ stackOrdered p.stackBytes 0 p.args then
      some ports
    else none

abbrev Frame := Location → Option Value

def emptyFrame : Frame := fun _ => none

def put (f : Frame) (l : Location) (v : Value) : Frame :=
  fun k => if k = l then some v else f k

def marshal (f : Frame) : List Location → List Value → Frame
  | l :: ls, v :: vs => marshal (put f l v) ls vs
  | _, _ => f

def unmarshal (f : Frame) : List Location → Option (List Value)
  | [] => some []
  | l :: ls => do
    let v ← f l
    let vs ← unmarshal f ls
    return v :: vs

theorem marshal_frame (f : Frame) (ls : List Location) (vs : List Value)
    (key : Location) (outside : key ∉ ls) : marshal f ls vs key = f key := by
  induction ls generalizing f vs with
  | nil => rfl
  | cons l ls ih =>
    cases vs with
    | nil => rfl
    | cons v vs =>
      have h : key ≠ l ∧ key ∉ ls := by simpa using outside
      rw [marshal, ih _ _ h.2]
      exact ite_eq_right h.1

theorem marshal_roundtrip (f : Frame) (ls : List Location) (vs : List Value)
    (distinct : ls.Nodup) (arity : ls.length = vs.length) :
    unmarshal (marshal f ls vs) ls = some vs := by
  induction ls generalizing f vs with
  | nil =>
    cases vs with
    | nil => rfl
    | cons v vs => simp at arity
  | cons l ls ih =>
    cases vs with
    | nil => simp at arity
    | cons v vs =>
      obtain ⟨head, tail⟩ := List.nodup_cons.mp distinct
      have first : marshal (put f l v) ls vs l = some v := by
        rw [marshal_frame _ _ _ _ head]
        exact ite_eq_left rfl
      have rest := ih (put f l v) vs tail (Nat.succ.inj arity)
      simp [marshal, unmarshal, first, rest]

theorem safePorts_roundtrip {plan : Plan} {rs : RegSpec} {ports : Ports}
    (ok : safePorts plan rs = some ports)
    (f : Frame) (args results : List Value)
    (ha : ports.inputs.length = args.length)
    (hr : ports.results.length = results.length) :
    unmarshal (marshal f ports.inputs args) ports.inputs = some args ∧
    unmarshal (marshal f ports.results results) ports.results = some results := by
  have nd : ports.inputs.Nodup ∧ ports.results.Nodup := by
    unfold safePorts at ok
    split at ok
    · contradiction
    · split at ok
      · rename_i good
        cases ok
        exact ⟨good.1, good.2.1⟩
      · contradiction
  exact ⟨marshal_roundtrip f _ _ nd.1 ha, marshal_roundtrip f _ _ nd.2 hr⟩

def wordPorts (cc : Conv) (arity : Nat) : List Location :=
  (List.range arity).map (gpLocation cc)

theorem wordPorts_distinct (cc : Conv) (arity : Nat) :
    (wordPorts cc arity).Nodup := by
  have h : (List.range arity).Pairwise (· ≠ ·) := List.nodup_range
  exact h.map (gpLocation cc) (fun _ _ ne eq => ne (gpLocation_injective cc eq))

/-- `operands` is the ordered lowered port list, after runtime-dependent
environment delivery and any result-pointer insertion. For AArch64 the
dedicated x8 is handled separately. -/
theorem word_call (cc : Conv) (f : Frame) (operands : List Value) :
    let ls := wordPorts cc operands.length
    unmarshal (marshal f ls operands) ls = some operands :=
  marshal_roundtrip f _ _ (wordPorts_distinct cc _) (by simp [wordPorts])

theorem gp_outside_bank (cc : Conv) (r n : Nat) (hr : r ∉ cc.regs.gpArgs) :
    Location.gp r ∉ wordPorts cc n := by
  intro h
  obtain ⟨i, _, he⟩ := List.mem_map.mp h
  unfold gpLocation at he
  cases hi : cc.regs.gpArgs[i]? with
  | none => rw [hi] at he; contradiction
  | some k =>
    rw [hi] at he
    have eq : k = r := Location.gp.inj he
    subst k
    exact hr (List.mem_of_getElem? hi)

theorem arm_sret_preserved (f : Frame) (p : Ptr) (args : List Value) :
    let slots := wordPorts .armFast args.length
    marshal (put f (.gp 8) (.ptr p)) slots args (.gp 8) = some (.ptr p) := by
  dsimp only
  rw [marshal_frame _ _ _ _ (gp_outside_bank .armFast 8 _ (by decide))]
  exact ite_eq_left rfl

theorem sysv_pair_locations :
    ResultMode.outbound sysvRegs (.mixed true) = some [.fp 0, .gp 0] ∧
    ResultMode.outbound sysvRegs (.mixed false) = some [.gp 0, .fp 0] := by
  decide

theorem platform_inside_private :
    gpLocation (forCall .sysv64 .x86Fast .platform) 6 = .stack 0 ∧
    gpLocation (forCall .sysv64 .x86Fast .inherited) 6 = .gp 10 ∧
    gpLocation .x86Fast 7 = .gp 0 ∧ gpLocation .x86Fast 8 = .stack 0 := by
  decide

end Flurry.Neo.ABI

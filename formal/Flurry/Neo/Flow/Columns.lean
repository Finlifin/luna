import Flurry.Neo.Flow.Verify

/-!
Projection of compiler-neo/flow_ir/src/graph.fl. The extraction boundary is
the named SoA columns and decoded bit fields, not a guessed host struct ABI.
Reject inconsistent columns and truncated shared ExtraSlice ranges rather
than truncating with List.zip or accepting a short List.take.
-/
namespace Flurry.Neo.Flow.Columns

structure Slice where
  start : Nat := 0
  count : Nat := 0
  deriving Repr, DecidableEq, Inhabited

def Slice.fetch (s : Slice) (pool : List Nat) : Option (List Nat) :=
  if s.start + s.count < 2^32 ∧ s.start + s.count ≤ pool.length then
    some ((pool.drop s.start).take s.count)
  else none

theorem Slice.fetch_exact {s : Slice} {pool data : List Nat} (h : s.fetch pool = some data) :
    data.length = s.count ∧ s.start + s.count ≤ pool.length := by
  unfold fetch at h
  split at h
  · rename_i bounds
    cases h
    rw [List.length_take, List.length_drop]
    exact ⟨Nat.min_eq_left (by omega),bounds.2⟩
  · contradiction

def Slice.fetchVals (s : Slice) (pool : List Nat) : Option (List Val) := do
  let xs ← s.fetch pool
  xs.mapM Val.decode

def optionalId (word : Nat) : Option (Option Nat) :=
  if word ≥ 2^32 then none
  else if word = 0xffffffff then some none else some (some word)

theorem optionalId_live {word : Nat} (h : word < 0xffffffff) :
    optionalId word = some (some word) := by
  unfold optionalId
  rw [ite_eq_right (by omega),ite_eq_right (by omega)]

structure Hot where
  opcode : Nat
  flags : Flags
  isPacket : Bool
  reserved : Nat
  region : Nat
  ty : Nat
  data : Nat

structure Cold where
  span : Nat × Nat
  origin : Nat := 0xffffffff
  dialect : Nat := 0xffffffff
  proofTag : Nat := 0

structure RawRegion where
  kind : Nat
  purity : Nat
  owner : Nat := 0xffffffff
  parent : Nat := 0xffffffff
  args : Slice := {}
  results : Slice := {}
  stateIn : Slice := {}
  stateOut : Slice := {}
  nodes : Slice := {}

structure Image where
  hot : List Hot
  cold : List Cold
  regions : List RawRegion
  extra : List Nat := []
  envs : List Nat := []
  argTypes : List (Option Nat) := []
  chains : List StateChainKind := [.system_io]
  physicalKey : Nat := 0
  symbol : Nat := 0
  epoch : Nat := 0
  root : Nat := 0
  sret : Option Nat := none
  sretBytes : Nat := 0

def RawRegion.resolve (r : RawRegion) (pool : List Nat) : Option Region := do
  let kind ← RegionKind.decode r.kind
  let owner ← optionalId r.owner
  let parent ← optionalId r.parent
  let args ← r.args.fetchVals pool
  let results ← r.results.fetchVals pool
  let stateIn ← r.stateIn.fetch pool
  let stateOut ← r.stateOut.fetch pool
  let nodes ← r.nodes.fetch pool
  return { kind, purity := r.purity, owner, parent, args, results, stateIn, stateOut, nodes }

def Image.resolveNode (img : Image) (i : Nat) : Option Node := do
  let h ← img.hot[i]?
  let c ← img.cold[i]?
  let op ← Op.decode h.opcode
  let origin ← optionalId c.origin
  let dialectOp ← optionalId c.dialect
  guard (h.reserved < 16 ∧ h.data < 2^64)
  let flags := { h.flags with
    tailCall := h.reserved.testBit 0
    explicitSret := h.reserved.testBit 1
    abi := CallAbi.ofReserved h.reserved }
  let packet ← if h.isPacket then do pure (some (← Packet.readExtra img.extra h.data))
               else pure none
  return { op, region := h.region, ty := h.ty, data := h.data, flags, packet,
           span := c.span, proofTag := c.proofTag, dialectOp, origin, env := img.envs[i]?.getD 0 }

def Image.resolve (img : Image) : Option Graph := do
  guard (img.hot.length = img.cold.length)
  guard (img.envs.isEmpty || img.envs.length == img.hot.length)
  guard (img.extra.length < 2^32 ∧ img.epoch < 2^64)
  guard (img.extra.all (fun w => decide (w < 2^32)))
  let regions ← img.regions.mapM (fun r => r.resolve img.extra)
  let nodes ← (List.range img.hot.length).mapM img.resolveNode
  let sret ← match img.sret with
    | none => pure none
    | some v => do pure (some (← Val.decode v))
  return { nodes, regions, root := img.root, symbol := img.symbol, physicalKey := img.physicalKey,
           epoch := img.epoch, chains := img.chains, argTypes := img.argTypes, sret, sretBytes := img.sretBytes }

def Image.checkedGraph (img : Image) : Option Graph :=
  match img.resolve with
  | some g => if g.valid then some g else none
  | none => none

theorem Image.checked_valid {img : Image} {g : Graph} (h : img.checkedGraph = some g) :
    img.resolve = some g ∧ g.valid = true := by
  cases hx : img.resolve with
  | none => simp [checkedGraph,hx] at h
  | some r =>
    cases hr : r.valid with
    | false => simp [checkedGraph,hx,hr] at h
    | true =>
      have he : r = g := by simpa [checkedGraph,hx,hr] using h
      subst g
      exact ⟨rfl,hr⟩

theorem Image.cold_mismatch (img : Image) (h : img.hot.length ≠ img.cold.length) :
    img.resolve = none := by
  simp [resolve,guard,h]

theorem Image.lazy_empty (img : Image) (i : Nat) (h : img.envs = []) :
    img.envs[i]?.getD 0 = 0 := by simp [h]

/-- A full column image with an inline constant and an early exit packet.
    Shared extra starts with a schedule. Its next six words are the packet. -/
def literalImage (d : Nat) : Image :=
  { hot := [
      { opcode := 17, flags := {}, isPacket := false, reserved := 0, region := 0, ty := 22, data := d },
      { opcode := 10, flags := {}, isPacket := true, reserved := 0, region := 0, ty := 22,
        data := 2 + 6 * 2^32 }]
    cold := [{ span := (0,1) }, { span := (0,2) }]
    regions := [{ kind := 3, purity := 5, nodes := ⟨0,2⟩ }]
    extra := [0,1, 1,0,0,0,0x40000000,0] }

theorem port_decoded :
    ((literalImage 123).checkedGraph.bind (fun g => g.node? 1)).map Node.inputs =
      some [.out 0] := rfl

theorem truncated :
    ({ literalImage 123 with extra := [0,1, 1,0,0,0,0x40000000] } : Image).checkedGraph =
      none := rfl

end Flurry.Neo.Flow.Columns

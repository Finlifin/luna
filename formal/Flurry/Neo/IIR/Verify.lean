import Flurry.Neo.IIR.Dispatch

/-!
Checks over materialized IIR, after the semantic pool and layout world
have resolved all runtime substitutions. These checks do not establish
that a particular instance has been correctly elaborated from source.
-/
namespace Flurry.Neo.IIR

def Atom.live (u : IirUnit) (allowGlobal : Bool) : Atom → Bool
  | .slot i | .field i _ => i < u.locals.length
  | .rigid owner idx => owner == u.key.decl && idx < u.envParams.length
  | .globalAddress _ | .globalValue _ => allowGlobal

def validTy (p : Pool) (u : IirUnit) (t : Ty) : Bool :=
  t.core < niche && t.env < niche && (p.kind? t).isSome &&
    (t.env == 0 || (p.environments.lookup t.env).any (fun xs => xs.all (Atom.live u false)))

def Op.needsOrigin : Op → Bool
  | .call_direct | .call_indirect | .host_op | .intrinsic_op | .builtin_op | .dyn_cast | .dyn_call | .int_neg
  | .int_binary | .bit_index | .bit_slice | .bit_window | .bit_assign | .bit_update
  | .bit_write_ptr | .enum_variant_index | .read_ptr | .write_ptr | .error_wrap
  | .error_elim | .effect_computation | .effect_run | .effect_request | .effect_handle
  | .effect_resume | .cleanup_scope | .drop_call | .drop_trait_object | .runtime_check
  | .drop_call_ptr | .ptr_elem | .effect_using => true
  | _ => false

def Span.valid : Span → Bool
  | .synthetic => false
  | .source start len => len > 0 && start + len ≤ niche
  | .expansion e => e < niche

def Op.isDrop : Op → Bool
  | .drop_call | .drop_trait_object | .drop_call_ptr => true
  | _ => false

def Op.isCall : Op → Bool
  | .call_direct | .call_indirect => true
  | _ => false

def dropIds (u : IirUnit) (ids : List Nat) (unwind : Bool) : List Nat :=
  ids.filter fun j => (u.get? j).any fun d => d.op.isDrop && (d.a 2 == 1) == unwind

def validCleanup (u : IirUnit) (i : Inst) : Bool :=
  let ids := i.inputs.drop 1
  (ids.all fun j => (u.get? j).any fun d => d.op.isDrop) &&
  decide (dropIds u ids true = i.aux)

theorem unwind_exact {u : IirUnit} {i : Inst} (h : validCleanup u i = true) :
    dropIds u (i.inputs.drop 1) true = i.aux := by
  exact of_decide_eq_true (Bool.and_eq_true_iff.mp h).2

def validInvocation (u : IirUnit) (i : Inst) : Bool :=
  i.invocation?.any fun c =>
    c.deliveries.1 + c.deliveries.2 ≤ u.deliveries.length &&
    c.bindings.all (fun idx => idx == niche || idx < u.locals.length)

def validClosure (u : IirUnit) (i : Inst) : Bool :=
  i.closure?.any fun (params, caps) =>
    params.all (fun idx => idx < u.locals.length) &&
    caps.all fun c =>
      c.slot < u.locals.length &&
      match c.initial with
      | none => true
      | some j => (i.inputs[j+1]?.bind u.ty?) == some c.ty

def validHandler (p : Pool) (u : IirUnit) (i : Inst) : Bool :=
  i.slots?.any fun (slots, _) =>
    slots.all fun slot =>
      match p.kind? slot.signature with
      | some (.function formals result _ _) =>
        let verified := u.nonDirectVerified ||
          (slot.abi != .capturing && slot.abi != .asyncRequest)
        let roleOK := if slot.abi == .capturing then
            match slot.captureIndex with
            | some idx => formals[idx]?.any fun t => t.core == 11
            | none => (formals.filter fun t => t.core == 11).length == 1
          else true
        verified && roleOK &&
          slot.arms.all fun arm =>
            arm.pat < u.patterns.length &&
              (arm.condition.isNone || (arm.condition.bind u.ty?).any (fun t => t.core == 2)) &&
              (slot.abi != .asyncRequest || u.ty? arm.body == some result)
      | _ => false

def validTransfer (p : Pool) (i : Inst) (src : Ty) : Bool :=
  match i.a 0, i.a 1, p.kind? src, p.kind? i.ty with
  | 0, 1, _, some (.qualified _ row) => row.contains src
  | 1, _, some (.qualified _ _), _ => i.ty == ⟨2, 0⟩
  | 2, _, some (.qualified ok _), _ => i.ty == ok
  | 3, 0, _, some (.qualified ok _) => src == ok
  | 3, 2, some (.qualified inTy oldRow), some (.qualified outTy newRow) =>
    (inTy == outTy || inTy.core == 10) && oldRow.all newRow.contains
  | _, _, _, _ => false

def validCatch (u : IirUnit) (i : Inst) : Bool :=
  match i.inputs with
  | src :: check :: success :: _ =>
    (u.get? check).any (fun a =>
      a.op == .error_wrap && a.inputs == [src] && a.a 0 == 1) &&
    (u.get? success).any (fun b =>
      b.op == .error_wrap && b.inputs == [src] && b.a 0 == 2 &&
        (i.a 0 != 0 || b.ty == i.ty))
  | _ => false

def fieldsFit (actual fields : List Ty) : Bool :=
  actual.length == fields.length && (actual.zip fields).all fun (a, f) => a.fits f

def validAggregate (p : Pool) (i : Inst) (args : List Ty) : Bool :=
  match i.op, p.kind? i.ty with
  | .tuple, some (.product fs) => fieldsFit args fs
  | .array, some (.array item n) => n == args.length && args.all (·.fits item)
  | .anon_record, some (.product fs) =>
    if i.aux.isEmpty then fieldsFit args fs else
      i.aux.length == args.length && args.length == fs.length &&
      i.aux.eraseDups.length == args.length &&
      (args.zip i.aux).all fun (a, j) => fs[j]?.any a.fits
  | .record, some (.nominal decl fs) => i.a 0 == decl && fieldsFit args fs
  | .union_init, some (.union decl members) =>
    i.a 0 == decl && args.head?.any fun a => members.any a.fits
  | .variant_unit, some (.enumeration decl variants) =>
    i.a 0 == decl && variants[i.a 1]?.any Ty.isUnit
  | .variant_op, some (.enumeration decl variants) =>
    i.a 0 == decl && variants[i.a 1]?.any fun t =>
      (args.length == 1 && args.head?.any (·.fits t)) ||
      match p.kind? t with
      | some (.product fs) => fieldsFit args fs
      | _ => false
  | _, _ => false

def checkTypes (p : Pool) (u : IirUnit) (i : Inst) (args : List Ty) : Bool :=
  let out := i.ty
  let left := args.head?.getD ⟨niche, 0⟩
  let right := args[1]?.getD ⟨niche, 0⟩
  let k := p.kind? left
  let same := left == right && left == out
  match i.op with
  | .local => u.locals[i.data]? == some out
  | .let_local | .assign_local => u.locals[i.a 0]?.any left.fits
  | .int_neg => left == out && (k matches some (.integer _ _))
  | .float_neg => left == out && (k matches some (.float _ _))
  | .int_binary => same && (k matches some (.integer _ _)) && 64 ≤ i.a 0 && i.a 0 ≤ 68
  | .float_binary => same && (k matches some (.float _ _))
  | .scalar_cmp => left == right && out.core == 2
  | .bit_eq => left == right && out.core == 2 && (k matches some (.bits _))
  | .not_op => left == out && (left.core == 2 || (k matches some (.bits _)))
  | .and_op | .or_op => same && (left.core == 2 || (k matches some (.bits _)))
  | .bit_index => (k matches some (.bits _)) && right.core == 25 && out.core == 35
  | .bit_concat =>
    match k, p.kind? right, p.kind? out with
    | some (.bits a), some (.bits b), some (.bits c) => a + b == c
    | _, _, _ => false
  | .bit_slice =>
    (p.width? left).any (fun w => i.a 1 ≤ w) &&
      p.kind? out == some (.bits (i.a 1 - i.a 0))
  | .bit_window =>
    (p.kind? right matches some (.integer _ _)) && args[2]? == some right &&
      (p.kind? out matches some (.bits _))
  | .address_of => p.kind? out == some (.pointer left)
  | .read_ptr => k == some (.pointer out)
  | .write_ptr => match k with
    | some (.pointer t) => right.fits t
    | _ => false
  | .ptr_elem =>
    (p.kind? right matches some (.integer _ _)) &&
      match k with
      | some (.pointer t) => t == out
      | some (.array t _) => t == out
      | some (.product types) => types.contains out
      | _ => false
  | .optional_present => match p.kind? out with
    | some (.optional t) => left.fits t
    | _ => false
  | .optional_absent => (p.kind? out matches some (.optional _))
  | .block => i.a 0 == 0 || args.getLast?.any (·.fits out)
  | .if_op => left.core == 2 && (args.drop 1).all (·.fits out) &&
    (args.length == 3 || out.isUnit)
  | .tuple | .array | .anon_record | .record | .union_init | .variant_unit | .variant_op =>
    validAggregate p i args
  | .error_wrap => validTransfer p i left
  | .error_elim => (k matches some (.qualified _ _)) && validCatch u i
  | .effect_request =>
    (i.a 1 < 2 || u.nonDirectVerified) && (i.a 1 != 1 || args.isEmpty) &&
      match p.kind? ⟨i.a 4, i.a 5⟩ with
      | some (.function _ t _ _) => out == t
      | _ => false
  | .effect_handle => validHandler p u i
  | .effect_using => args[3]? == some out
  | .drop_call | .drop_trait_object =>
    i.a 0 < u.locals.length && i.a 5 + i.a 6 ≤ u.deliveries.length
  | .drop_call_ptr => i.a 5 + i.a 6 ≤ u.deliveries.length
  | .cleanup_scope => validCleanup u i
  | .match_op => validSwitch u i
  | .let_pattern => i.a 0 < u.patterns.length
  | .call_direct | .call_indirect => validInvocation u i
  | .closure => validClosure u i
  | .assign_place | .bit_assign | .bit_update => i.a 0 < u.locals.length
  | .enum_variant_index => out == ⟨25,0⟩ && (k matches some (.pointer _))
  | _ => true

def Inst.dependencies (i : Inst) : List Nat :=
  if i.op == .drop_call_ptr then i.a 0 :: i.inputs else i.inputs

def Inst.postorder (idx : Nat) (i : Inst) : Bool :=
  i.dependencies.all (fun j => j < idx)

def checkInst (p : Pool) (u : IirUnit) (idx : Nat) : Bool :=
  (u.get? idx).any fun i =>
    i.data < 2 ^ 64 && i.aux.all (fun x => x ≤ niche) && i.shape &&
    validTy p u i.ty && (!i.op.needsOrigin || u.spans[idx]?.any Span.valid) &&
    (i.inputs.mapM u.ty?).any (checkTypes p u i)

def checkTables (p : Pool) (u : IirUnit) : Bool :=
  u.spans.length == u.body.length && u.key.decl == u.physicalKey.decl &&
  u.locals.all (validTy p u) && validTy p u u.retTy &&
  (u.errorRow == ⟨47, 0⟩ || (p.errorRows.lookup u.errorRow).isSome) &&
  (u.effectRow == ⟨49, 0⟩ || (p.effectRows.lookup u.effectRow).isSome) &&
  u.params.all (fun a => validTy p u a.ty && (a.slot.isNone ||
    a.slot.any fun idx => u.locals[idx]? == some a.ty)) &&
  u.envParams.all (fun j => j < u.locals.length) &&
  u.deliveries.all (Atom.live u true) &&
  u.cBarriers.all (fun j => (u.get? j).any (fun i => i.op.isCall)) &&
  u.coldCalls.all (fun j => !u.cBarriers.contains j && (u.get? j).any (fun i => i.op.isCall)) &&
  (u.callees.map Prod.fst).eraseDups.length == u.callees.length &&
  u.callees.all (fun (j, key) => (u.get? j).any fun i =>
    match i.op with
    | .fn_ref => i.data == key.decl
    | .call_direct => i.a 0 == key.decl
    | .drop_call | .drop_trait_object | .drop_call_ptr => i.a 3 == key.decl
    | _ => false)

def ordered (u : IirUnit) : Bool :=
  (List.range u.body.length).all fun j => (u.get? j).any (Inst.postorder j)

def checkUnit (p : Pool) (u : IirUnit) : Bool :=
  ordered u && (u.root < u.body.length && u.body.length ≤ niche &&
    checkTables p u && (List.range u.body.length).all (checkInst p u))

inductive Dependency (u : IirUnit) : Nat → Nat → Prop where
  | edge {parent child : Nat} {i : Inst} :
      u.get? parent = some i → child ∈ i.dependencies → Dependency u parent child
  | trans {a b c : Nat} : Dependency u a b → Dependency u b c → Dependency u a c

theorem Dependency.decreases {u : IirUnit} {a b : Nat} (h : Dependency u a b)
    (order : ordered u = true) : b < a := by
  induction h with
  | @edge parent child i row mem =>
    have lt : parent < u.body.length := by
      by_cases not_lt : parent < u.body.length
      · exact not_lt
      have eq : u.body[parent]? = none := List.getElem?_eq_none_iff.mpr (by omega)
      unfold IirUnit.get? at row
      rw [eq] at row
      contradiction
    unfold ordered at order
    have ht := List.all_eq_true.mp order parent (List.mem_range.mpr lt)
    rw [row] at ht
    change i.dependencies.all (fun j => decide (j < parent)) = true at ht
    exact of_decide_eq_true (List.all_eq_true.mp ht child mem)
  | trans _ _ h₁ h₂ => exact Nat.lt_trans h₂ h₁

theorem check_acyclic {u : IirUnit} {p : Pool} (h : checkUnit p u = true)
    (id : Nat) : ¬ Dependency u id id := by
  intro cycle
  exact Nat.lt_irrefl id (cycle.decreases (Bool.and_eq_true_iff.mp h).1)

-- Lexical control edges use a separate stack. The same instruction may
-- occur under different binders, so caching by instruction alone is unsound.
def wellScoped (u : IirUnit) : Nat → Nat → List Nat → Bool → Bool
  | 0, _, _, _ => false
  | fuel+1, id, labels, inArm =>
    (u.get? id).any fun i =>
      match i.op with
      | .loop_op => i.inputs.all fun j => wellScoped u fuel j (i.a 0 :: labels) inArm
      | .break_op | .continue_op =>
        labels.contains (i.a 0) && i.inputs.all (fun j => wellScoped u fuel j labels inArm)
      | .effect_resume => inArm && i.inputs.all (fun j => wellScoped u fuel j labels inArm)
      | .closure =>
        i.inputs.head?.any (fun j => wellScoped u fuel j [] false) &&
          (i.inputs.drop 1).all fun j => wellScoped u fuel j labels inArm
      | .effect_handle =>
        i.inputs.head?.any (fun j => wellScoped u fuel j labels inArm) &&
          (i.inputs.drop 1).all fun j => wellScoped u fuel j labels true
      | _ => i.inputs.all fun j => wellScoped u fuel j labels inArm

def checkProgram (p : Program) : Bool :=
  p.entry < p.units.length &&
    p.units.all fun u => checkUnit p.pool u && wellScoped u u.body.length u.root [] false

end Flurry.Neo.IIR

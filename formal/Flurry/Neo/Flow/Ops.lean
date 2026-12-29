/- Generated from compiler-neo/flow_ir/src/ops.fl by generate_ops.py. -/
import Std

namespace Flurry.Neo.Flow

inductive RegionKind where
  | seq
  | gamma
  | theta
  | fn_region
  | handle
  deriving DecidableEq, Repr, Inhabited

def RegionKind.code : RegionKind → Nat
  | .seq => 0
  | .gamma => 1
  | .theta => 2
  | .fn_region => 3
  | .handle => 4

def RegionKind.decode : Nat → Option RegionKind
  | 0 => some .seq
  | 1 => some .gamma
  | 2 => some .theta
  | 3 => some .fn_region
  | 4 => some .handle
  | _ => none

@[simp] theorem RegionKind.decode_code (a : RegionKind) : RegionKind.decode a.code = some a := by
  cases a <;> rfl

inductive OverflowMode where
  | checked_trap
  | wrapping
  | saturating
  | elided_proven
  deriving DecidableEq, Repr, Inhabited

def OverflowMode.code : OverflowMode → Nat
  | .checked_trap => 0
  | .wrapping => 1
  | .saturating => 2
  | .elided_proven => 3

def OverflowMode.decode : Nat → Option OverflowMode
  | 0 => some .checked_trap
  | 1 => some .wrapping
  | 2 => some .saturating
  | 3 => some .elided_proven
  | _ => none

@[simp] theorem OverflowMode.decode_code (a : OverflowMode) : OverflowMode.decode a.code = some a := by
  cases a <;> rfl

inductive EarlyExitKind where
  | ret_val
  | break_loop
  | continue_loop
  | err_propagate
  deriving DecidableEq, Repr, Inhabited

def EarlyExitKind.code : EarlyExitKind → Nat
  | .ret_val => 0
  | .break_loop => 1
  | .continue_loop => 2
  | .err_propagate => 3

def EarlyExitKind.decode : Nat → Option EarlyExitKind
  | 0 => some .ret_val
  | 1 => some .break_loop
  | 2 => some .continue_loop
  | 3 => some .err_propagate
  | _ => none

@[simp] theorem EarlyExitKind.decode_code (a : EarlyExitKind) : EarlyExitKind.decode a.code = some a := by
  cases a <;> rfl

inductive Op where
  | seq_node
  | gamma_branch
  | gamma_switch
  | theta_loop
  | lambda_fn
  | handle_scope
  | apply_direct
  | apply_indirect
  | apply_dyn
  | intrinsic_call
  | early_exit
  | const_unit
  | const_int
  | const_float
  | const_str
  | const_sym
  | const_term
  | fn_addr
  | static_addr
  | const_addr
  | stack_slot
  | int_unary
  | int_binary
  | float_unary
  | float_binary
  | scalar_cmp
  | bool_logic
  | scalar_conv
  | bit_eq
  | bit_index
  | bit_concat
  | bit_slice
  | bit_window
  | bit_update
  | simd_op
  | simd_mem
  | region_out
  | tuple_make
  | array_make
  | record_make
  | variant_make
  | union_make
  | field_get
  | enum_tag_get
  | ptr_field
  | ptr_elem
  | mem_load
  | mem_store
  | bit_mem_write
  | dyn_cast
  | opt_some
  | opt_none
  | err_wrap
  | err_elim
  | eff_request
  | eff_resume
  | eff_stack_pool
  | osdc_drop_node
  | osdc_drop_call
  | runtime_trap
  | atomic_op
  | cpu_hint
  | read_cycle_counter
  | byte_scan_vec
  | dialect_ext
  deriving DecidableEq, Repr, Inhabited

def Op.code : Op → Nat
  | .seq_node => 0
  | .gamma_branch => 1
  | .gamma_switch => 2
  | .theta_loop => 3
  | .lambda_fn => 4
  | .handle_scope => 5
  | .apply_direct => 6
  | .apply_indirect => 7
  | .apply_dyn => 8
  | .intrinsic_call => 9
  | .early_exit => 10
  | .const_unit => 16
  | .const_int => 17
  | .const_float => 18
  | .const_str => 19
  | .const_sym => 20
  | .const_term => 21
  | .fn_addr => 22
  | .static_addr => 23
  | .const_addr => 24
  | .stack_slot => 25
  | .int_unary => 28
  | .int_binary => 29
  | .float_unary => 30
  | .float_binary => 31
  | .scalar_cmp => 32
  | .bool_logic => 33
  | .scalar_conv => 34
  | .bit_eq => 35
  | .bit_index => 36
  | .bit_concat => 37
  | .bit_slice => 38
  | .bit_window => 39
  | .bit_update => 40
  | .simd_op => 41
  | .simd_mem => 42
  | .region_out => 43
  | .tuple_make => 46
  | .array_make => 47
  | .record_make => 48
  | .variant_make => 49
  | .union_make => 50
  | .field_get => 51
  | .enum_tag_get => 52
  | .ptr_field => 53
  | .ptr_elem => 54
  | .mem_load => 55
  | .mem_store => 56
  | .bit_mem_write => 57
  | .dyn_cast => 58
  | .opt_some => 59
  | .opt_none => 60
  | .err_wrap => 61
  | .err_elim => 62
  | .eff_request => 63
  | .eff_resume => 64
  | .eff_stack_pool => 65
  | .osdc_drop_node => 66
  | .osdc_drop_call => 67
  | .runtime_trap => 68
  | .atomic_op => 69
  | .cpu_hint => 70
  | .read_cycle_counter => 71
  | .byte_scan_vec => 72
  | .dialect_ext => 73

def Op.decode : Nat → Option Op
  | 0 => some .seq_node
  | 1 => some .gamma_branch
  | 2 => some .gamma_switch
  | 3 => some .theta_loop
  | 4 => some .lambda_fn
  | 5 => some .handle_scope
  | 6 => some .apply_direct
  | 7 => some .apply_indirect
  | 8 => some .apply_dyn
  | 9 => some .intrinsic_call
  | 10 => some .early_exit
  | 16 => some .const_unit
  | 17 => some .const_int
  | 18 => some .const_float
  | 19 => some .const_str
  | 20 => some .const_sym
  | 21 => some .const_term
  | 22 => some .fn_addr
  | 23 => some .static_addr
  | 24 => some .const_addr
  | 25 => some .stack_slot
  | 28 => some .int_unary
  | 29 => some .int_binary
  | 30 => some .float_unary
  | 31 => some .float_binary
  | 32 => some .scalar_cmp
  | 33 => some .bool_logic
  | 34 => some .scalar_conv
  | 35 => some .bit_eq
  | 36 => some .bit_index
  | 37 => some .bit_concat
  | 38 => some .bit_slice
  | 39 => some .bit_window
  | 40 => some .bit_update
  | 41 => some .simd_op
  | 42 => some .simd_mem
  | 43 => some .region_out
  | 46 => some .tuple_make
  | 47 => some .array_make
  | 48 => some .record_make
  | 49 => some .variant_make
  | 50 => some .union_make
  | 51 => some .field_get
  | 52 => some .enum_tag_get
  | 53 => some .ptr_field
  | 54 => some .ptr_elem
  | 55 => some .mem_load
  | 56 => some .mem_store
  | 57 => some .bit_mem_write
  | 58 => some .dyn_cast
  | 59 => some .opt_some
  | 60 => some .opt_none
  | 61 => some .err_wrap
  | 62 => some .err_elim
  | 63 => some .eff_request
  | 64 => some .eff_resume
  | 65 => some .eff_stack_pool
  | 66 => some .osdc_drop_node
  | 67 => some .osdc_drop_call
  | 68 => some .runtime_trap
  | 69 => some .atomic_op
  | 70 => some .cpu_hint
  | 71 => some .read_cycle_counter
  | 72 => some .byte_scan_vec
  | 73 => some .dialect_ext
  | _ => none

@[simp] theorem Op.decode_code (a : Op) : Op.decode a.code = some a := by
  cases a <;> rfl

inductive SimdSubOp where
  | splat
  | cmpeq
  | cmpgt_s
  | cmplt_u
  | bit_and
  | bit_or
  | bit_xor
  | bit_andnot
  | add
  | sub
  | min_u
  | max_u
  | shuf_lut
  | msb_mask
  | srl_nibble
  | select
  | extract_lane
  | bit_not
  | cmpeq_mask
  | cmpne_mask
  | cmplt_u_mask
  | cmple_u_mask
  | cmpgt_u_mask
  | cmpge_u_mask
  | cmplt_s_mask
  | cmple_s_mask
  | cmpgt_s_mask
  | cmpge_s_mask
  | reduce_add
  | reduce_xor
  | select_bitmask
  | mul
  | mul_u32_to_u64
  | shl_imm
  | shr_u_imm
  | sar_s_imm
  | shl_vec
  | shr_u_vec
  | sar_s_vec
  | rotr_imm
  | min_s
  | max_s
  | reduce_min_s
  | reduce_max_s
  | reduce_min_u
  | reduce_max_u
  | interleave_lo
  | interleave_hi
  | shl_scalar
  | shr_u_scalar
  | sar_s_scalar
  | float_add
  | float_sub
  | float_mul
  | float_div
  deriving DecidableEq, Repr, Inhabited

def SimdSubOp.code : SimdSubOp → Nat
  | .splat => 0
  | .cmpeq => 1
  | .cmpgt_s => 2
  | .cmplt_u => 3
  | .bit_and => 4
  | .bit_or => 5
  | .bit_xor => 6
  | .bit_andnot => 7
  | .add => 8
  | .sub => 9
  | .min_u => 10
  | .max_u => 11
  | .shuf_lut => 12
  | .msb_mask => 13
  | .srl_nibble => 14
  | .select => 15
  | .extract_lane => 16
  | .bit_not => 17
  | .cmpeq_mask => 18
  | .cmpne_mask => 19
  | .cmplt_u_mask => 20
  | .cmple_u_mask => 21
  | .cmpgt_u_mask => 22
  | .cmpge_u_mask => 23
  | .cmplt_s_mask => 24
  | .cmple_s_mask => 25
  | .cmpgt_s_mask => 26
  | .cmpge_s_mask => 27
  | .reduce_add => 28
  | .reduce_xor => 29
  | .select_bitmask => 30
  | .mul => 31
  | .mul_u32_to_u64 => 32
  | .shl_imm => 33
  | .shr_u_imm => 34
  | .sar_s_imm => 35
  | .shl_vec => 36
  | .shr_u_vec => 37
  | .sar_s_vec => 38
  | .rotr_imm => 39
  | .min_s => 40
  | .max_s => 41
  | .reduce_min_s => 42
  | .reduce_max_s => 43
  | .reduce_min_u => 44
  | .reduce_max_u => 45
  | .interleave_lo => 46
  | .interleave_hi => 47
  | .shl_scalar => 48
  | .shr_u_scalar => 49
  | .sar_s_scalar => 50
  | .float_add => 51
  | .float_sub => 52
  | .float_mul => 53
  | .float_div => 54

def SimdSubOp.decode : Nat → Option SimdSubOp
  | 0 => some .splat
  | 1 => some .cmpeq
  | 2 => some .cmpgt_s
  | 3 => some .cmplt_u
  | 4 => some .bit_and
  | 5 => some .bit_or
  | 6 => some .bit_xor
  | 7 => some .bit_andnot
  | 8 => some .add
  | 9 => some .sub
  | 10 => some .min_u
  | 11 => some .max_u
  | 12 => some .shuf_lut
  | 13 => some .msb_mask
  | 14 => some .srl_nibble
  | 15 => some .select
  | 16 => some .extract_lane
  | 17 => some .bit_not
  | 18 => some .cmpeq_mask
  | 19 => some .cmpne_mask
  | 20 => some .cmplt_u_mask
  | 21 => some .cmple_u_mask
  | 22 => some .cmpgt_u_mask
  | 23 => some .cmpge_u_mask
  | 24 => some .cmplt_s_mask
  | 25 => some .cmple_s_mask
  | 26 => some .cmpgt_s_mask
  | 27 => some .cmpge_s_mask
  | 28 => some .reduce_add
  | 29 => some .reduce_xor
  | 30 => some .select_bitmask
  | 31 => some .mul
  | 32 => some .mul_u32_to_u64
  | 33 => some .shl_imm
  | 34 => some .shr_u_imm
  | 35 => some .sar_s_imm
  | 36 => some .shl_vec
  | 37 => some .shr_u_vec
  | 38 => some .sar_s_vec
  | 39 => some .rotr_imm
  | 40 => some .min_s
  | 41 => some .max_s
  | 42 => some .reduce_min_s
  | 43 => some .reduce_max_s
  | 44 => some .reduce_min_u
  | 45 => some .reduce_max_u
  | 46 => some .interleave_lo
  | 47 => some .interleave_hi
  | 48 => some .shl_scalar
  | 49 => some .shr_u_scalar
  | 50 => some .sar_s_scalar
  | 51 => some .float_add
  | 52 => some .float_sub
  | 53 => some .float_mul
  | 54 => some .float_div
  | _ => none

@[simp] theorem SimdSubOp.decode_code (a : SimdSubOp) : SimdSubOp.decode a.code = some a := by
  cases a <;> rfl

inductive SimdMemMode where
  | loadu
  | loada
  | storeu
  | storea
  | masked_load
  | masked_store
  deriving DecidableEq, Repr, Inhabited

def SimdMemMode.code : SimdMemMode → Nat
  | .loadu => 0
  | .loada => 1
  | .storeu => 2
  | .storea => 3
  | .masked_load => 4
  | .masked_store => 5

def SimdMemMode.decode : Nat → Option SimdMemMode
  | 0 => some .loadu
  | 1 => some .loada
  | 2 => some .storeu
  | 3 => some .storea
  | 4 => some .masked_load
  | 5 => some .masked_store
  | _ => none

@[simp] theorem SimdMemMode.decode_code (a : SimdMemMode) : SimdMemMode.decode a.code = some a := by
  cases a <;> rfl

inductive AtomicOp where
  | load
  | store
  | swap
  | cmpxchg
  | cmpxchg_weak
  | fetch_add
  | fetch_sub
  | fence
  | compiler_fence
  | load_fence
  | store_fence
  deriving DecidableEq, Repr, Inhabited

def AtomicOp.code : AtomicOp → Nat
  | .load => 0
  | .store => 1
  | .swap => 2
  | .cmpxchg => 3
  | .cmpxchg_weak => 4
  | .fetch_add => 5
  | .fetch_sub => 6
  | .fence => 7
  | .compiler_fence => 8
  | .load_fence => 9
  | .store_fence => 10

def AtomicOp.decode : Nat → Option AtomicOp
  | 0 => some .load
  | 1 => some .store
  | 2 => some .swap
  | 3 => some .cmpxchg
  | 4 => some .cmpxchg_weak
  | 5 => some .fetch_add
  | 6 => some .fetch_sub
  | 7 => some .fence
  | 8 => some .compiler_fence
  | 9 => some .load_fence
  | 10 => some .store_fence
  | _ => none

@[simp] theorem AtomicOp.decode_code (a : AtomicOp) : AtomicOp.decode a.code = some a := by
  cases a <;> rfl

inductive AtomicOrdering where
  | relaxed
  | acquire
  | release
  | acq_rel
  | seq_cst
  deriving DecidableEq, Repr, Inhabited

def AtomicOrdering.code : AtomicOrdering → Nat
  | .relaxed => 0
  | .acquire => 1
  | .release => 2
  | .acq_rel => 3
  | .seq_cst => 4

def AtomicOrdering.decode : Nat → Option AtomicOrdering
  | 0 => some .relaxed
  | 1 => some .acquire
  | 2 => some .release
  | 3 => some .acq_rel
  | 4 => some .seq_cst
  | _ => none

@[simp] theorem AtomicOrdering.decode_code (a : AtomicOrdering) : AtomicOrdering.decode a.code = some a := by
  cases a <;> rfl

inductive CpuHint where
  | pause
  | prefetch_t0
  | prefetch_t1
  | prefetch_nta
  deriving DecidableEq, Repr, Inhabited

def CpuHint.code : CpuHint → Nat
  | .pause => 0
  | .prefetch_t0 => 1
  | .prefetch_t1 => 2
  | .prefetch_nta => 3

def CpuHint.decode : Nat → Option CpuHint
  | 0 => some .pause
  | 1 => some .prefetch_t0
  | 2 => some .prefetch_t1
  | 3 => some .prefetch_nta
  | _ => none

@[simp] theorem CpuHint.decode_code (a : CpuHint) : CpuHint.decode a.code = some a := by
  cases a <;> rfl

inductive IntBinOp where
  | int_add
  | int_sub
  | int_mul
  | bit_and
  | bit_or
  | bit_xor
  | bit_shl
  | bit_shr
  | bit_sar
  | int_sdiv
  | int_udiv
  | int_srem
  | int_urem
  | bit_rotl
  | bit_rotr
  | bit_andn
  | bit_bextr
  | bit_blsr
  | bit_blsi
  | bit_popcnt
  | bit_tzcnt
  | bit_lzcnt
  | bit_pext
  | simd_byte_lut
  | simd_prefix_xor
  | cmov_select
  | bit_pdep
  | int_mulhi_u
  | int_mulhi_s
  | int_mulhi_u32
  | int_mulhi_s32
  deriving DecidableEq, Repr, Inhabited

def IntBinOp.code : IntBinOp → Nat
  | .int_add => 0
  | .int_sub => 1
  | .int_mul => 2
  | .bit_and => 3
  | .bit_or => 4
  | .bit_xor => 5
  | .bit_shl => 6
  | .bit_shr => 7
  | .bit_sar => 8
  | .int_sdiv => 9
  | .int_udiv => 10
  | .int_srem => 11
  | .int_urem => 12
  | .bit_rotl => 13
  | .bit_rotr => 14
  | .bit_andn => 15
  | .bit_bextr => 16
  | .bit_blsr => 17
  | .bit_blsi => 18
  | .bit_popcnt => 19
  | .bit_tzcnt => 20
  | .bit_lzcnt => 21
  | .bit_pext => 22
  | .simd_byte_lut => 23
  | .simd_prefix_xor => 24
  | .cmov_select => 25
  | .bit_pdep => 26
  | .int_mulhi_u => 27
  | .int_mulhi_s => 28
  | .int_mulhi_u32 => 29
  | .int_mulhi_s32 => 30

def IntBinOp.decode : Nat → Option IntBinOp
  | 0 => some .int_add
  | 1 => some .int_sub
  | 2 => some .int_mul
  | 3 => some .bit_and
  | 4 => some .bit_or
  | 5 => some .bit_xor
  | 6 => some .bit_shl
  | 7 => some .bit_shr
  | 8 => some .bit_sar
  | 9 => some .int_sdiv
  | 10 => some .int_udiv
  | 11 => some .int_srem
  | 12 => some .int_urem
  | 13 => some .bit_rotl
  | 14 => some .bit_rotr
  | 15 => some .bit_andn
  | 16 => some .bit_bextr
  | 17 => some .bit_blsr
  | 18 => some .bit_blsi
  | 19 => some .bit_popcnt
  | 20 => some .bit_tzcnt
  | 21 => some .bit_lzcnt
  | 22 => some .bit_pext
  | 23 => some .simd_byte_lut
  | 24 => some .simd_prefix_xor
  | 25 => some .cmov_select
  | 26 => some .bit_pdep
  | 27 => some .int_mulhi_u
  | 28 => some .int_mulhi_s
  | 29 => some .int_mulhi_u32
  | 30 => some .int_mulhi_s32
  | _ => none

@[simp] theorem IntBinOp.decode_code (a : IntBinOp) : IntBinOp.decode a.code = some a := by
  cases a <;> rfl

inductive FloatBinOp where
  | add
  | sub
  | mul
  | div
  | min
  | max
  | rem
  deriving DecidableEq, Repr, Inhabited

def FloatBinOp.code : FloatBinOp → Nat
  | .add => 0
  | .sub => 1
  | .mul => 2
  | .div => 3
  | .min => 4
  | .max => 5
  | .rem => 6

def FloatBinOp.decode : Nat → Option FloatBinOp
  | 0 => some .add
  | 1 => some .sub
  | 2 => some .mul
  | 3 => some .div
  | 4 => some .min
  | 5 => some .max
  | 6 => some .rem
  | _ => none

@[simp] theorem FloatBinOp.decode_code (a : FloatBinOp) : FloatBinOp.decode a.code = some a := by
  cases a <;> rfl

inductive FloatUnOp where
  | neg
  | sqrt
  | floor
  | ceil
  | trunc
  | round
  deriving DecidableEq, Repr, Inhabited

def FloatUnOp.code : FloatUnOp → Nat
  | .neg => 0
  | .sqrt => 1
  | .floor => 2
  | .ceil => 3
  | .trunc => 4
  | .round => 5

def FloatUnOp.decode : Nat → Option FloatUnOp
  | 0 => some .neg
  | 1 => some .sqrt
  | 2 => some .floor
  | 3 => some .ceil
  | 4 => some .trunc
  | 5 => some .round
  | _ => none

@[simp] theorem FloatUnOp.decode_code (a : FloatUnOp) : FloatUnOp.decode a.code = some a := by
  cases a <;> rfl

inductive ScalarConvKind where
  | identity
  | sext32
  | f32_to_f64
  | f64_to_f32
  | i64_to_f32
  | i64_to_f64
  | u64_to_f32
  | u64_to_f64
  | f32_to_i64
  | f64_to_i64
  | f32_to_u64
  | f64_to_u64
  | f32_to_u8_sat
  | f64_to_u8_sat
  | f32_to_u16_sat
  | f64_to_u16_sat
  | f32_to_u32_sat
  | f64_to_u32_sat
  deriving DecidableEq, Repr, Inhabited

def ScalarConvKind.code : ScalarConvKind → Nat
  | .identity => 0
  | .sext32 => 1
  | .f32_to_f64 => 2
  | .f64_to_f32 => 3
  | .i64_to_f32 => 4
  | .i64_to_f64 => 5
  | .u64_to_f32 => 6
  | .u64_to_f64 => 7
  | .f32_to_i64 => 8
  | .f64_to_i64 => 9
  | .f32_to_u64 => 10
  | .f64_to_u64 => 11
  | .f32_to_u8_sat => 12
  | .f64_to_u8_sat => 13
  | .f32_to_u16_sat => 14
  | .f64_to_u16_sat => 15
  | .f32_to_u32_sat => 16
  | .f64_to_u32_sat => 17

def ScalarConvKind.decode : Nat → Option ScalarConvKind
  | 0 => some .identity
  | 1 => some .sext32
  | 2 => some .f32_to_f64
  | 3 => some .f64_to_f32
  | 4 => some .i64_to_f32
  | 5 => some .i64_to_f64
  | 6 => some .u64_to_f32
  | 7 => some .u64_to_f64
  | 8 => some .f32_to_i64
  | 9 => some .f64_to_i64
  | 10 => some .f32_to_u64
  | 11 => some .f64_to_u64
  | 12 => some .f32_to_u8_sat
  | 13 => some .f64_to_u8_sat
  | 14 => some .f32_to_u16_sat
  | 15 => some .f64_to_u16_sat
  | 16 => some .f32_to_u32_sat
  | 17 => some .f64_to_u32_sat
  | _ => none

@[simp] theorem ScalarConvKind.decode_code (a : ScalarConvKind) : ScalarConvKind.decode a.code = some a := by
  cases a <;> rfl

inductive CmpKind where
  | overflow
  | not_overflow
  | ult
  | uge
  | eq
  | ne
  | ule
  | ugt
  | sign
  | not_sign
  | parity
  | not_parity
  | slt
  | sge
  | sle
  | sgt
  deriving DecidableEq, Repr, Inhabited

def CmpKind.code : CmpKind → Nat
  | .overflow => 0
  | .not_overflow => 1
  | .ult => 2
  | .uge => 3
  | .eq => 4
  | .ne => 5
  | .ule => 6
  | .ugt => 7
  | .sign => 8
  | .not_sign => 9
  | .parity => 10
  | .not_parity => 11
  | .slt => 12
  | .sge => 13
  | .sle => 14
  | .sgt => 15

def CmpKind.decode : Nat → Option CmpKind
  | 0 => some .overflow
  | 1 => some .not_overflow
  | 2 => some .ult
  | 3 => some .uge
  | 4 => some .eq
  | 5 => some .ne
  | 6 => some .ule
  | 7 => some .ugt
  | 8 => some .sign
  | 9 => some .not_sign
  | 10 => some .parity
  | 11 => some .not_parity
  | 12 => some .slt
  | 13 => some .sge
  | 14 => some .sle
  | 15 => some .sgt
  | _ => none

@[simp] theorem CmpKind.decode_code (a : CmpKind) : CmpKind.decode a.code = some a := by
  cases a <;> rfl

end Flurry.Neo.Flow

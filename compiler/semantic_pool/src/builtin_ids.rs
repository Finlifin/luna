//! Closed compiler-recognized `'builtin` identity tags for host/comptime
//! intrinsic enum families and language-item declaration anchors.
//!
//! Wire codes are shared 1-to-1 across Stage-0 (`compiler/`) and Neo (`compiler-neo/`):
//! - `1..=99`   : Host / comptime intrinsic enum identities
//! - `200..=399`: Builtin language-item declaration anchors (`Once`, `Copy`, ...)

/// Closed compiler-recognized identity produced exclusively by `.sym'builtin`.
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum BuiltinAttrId {
    // ── Host & Comptime Intrinsic Enum Identities (1..=99) ──────────────────
    HostIntrinsicScalar = 1,
    HostIntrinsicMemory = 2,
    HostIntrinsicAtomic = 3,
    HostIntrinsicControl = 4,
    HostIntrinsicContinuation = 5,
    ComptimeIntrinsicScalar = 6,
    HostIntrinsicSystem = 7,
    HostIntrinsicX86 = 8,
    HostIntrinsicAArch64 = 9,
    HostIntrinsicLlvmSimd = 10,

    // ── Resource & Marker Traits (200..=209) ────────────────────────────────
    LangLinear = 200,
    LangOnce = 201,
    LangClone = 202,
    LangCopy = 203,
    LangDrop = 204,
    LangSend = 205,
    LangSync = 206,
    LangDefault = 207,
    LangOptionCase = 208,

    // ── Pattern View & Stable Pattern View Traits (210..=229) ───────────────
    LangListPatternView = 210,
    LangStableListPatternView = 211,
    LangListPatternViewEndless = 212,
    LangStableListPatternViewEndless = 213,
    LangRangePatternView = 214,
    LangStableRangePatternView = 215,
    LangConcatPatternView = 216,
    LangStableConcatPatternView = 217,
    LangMapPatternView = 218,
    LangStableMapPatternView = 219,
    LangStructPatternView = 220,
    LangStableStructPatternView = 221,
    LangVariantPatternView = 222,
    LangStableVariantPatternView = 223,
    LangTuplePatternView = 224,
    LangStableTuplePatternView = 225,

    // ── Capability, Effect, Collector & Memory-View Traits (230..=249) ──────
    LangHandleError = 230,
    LangHandleEffect = 231,
    LangHandleCapturingEffect = 232,
    LangAwait = 233,
    LangAsyncRuntime = 234,
    LangImplicitPassing = 235,
    LangVariadicCollector = 236,
    LangExtendedVariadicCollector = 237,
    LangTryVariadicCollector = 238,
    LangLiteralInto = 239,
    LangStackPool = 240,
    LangAsCell = 241,
    LangMemoryViewTrait = 242,
    LangAsRange = 243,

    // ── Operator, Comparison, Iteration & Indexing Traits (250..=279) ───────
    LangEq = 250,
    LangOrd = 251,
    LangAdd = 252,
    LangSub = 253,
    LangMul = 254,
    LangDiv = 255,
    LangRem = 256,
    LangLt = 257,
    LangGt = 258,
    LangNeg = 259,
    LangNot = 260,
    LangImplies = 261,
    LangIndex = 262,
    LangIndexMut = 263,
    LangIterator = 264,
    LangIntoIterator = 265,
    LangAddAssign = 266,
    LangSubAssign = 267,
    LangMulAssign = 268,
    LangDivAssign = 269,
    LangRemAssign = 270,

    // ── Comptime Traits (280..=299) ────────────────────────────────────
    LangComptimeEq = 280,
    LangComptimeOrd = 281,
    LangComptimeAdd = 282,
    LangComptimeSub = 283,
    LangComptimeMul = 284,
    LangComptimeDiv = 285,
    LangComptimeRem = 286,
    LangComptimeLt = 287,
    LangComptimeGt = 288,
    LangComptimeNeg = 289,
    LangComptimeNot = 290,
    LangComptimeImplies = 291,
    LangComptimeIndex = 292,
    LangComptimeIterator = 293,
    LangComptimeIntoIterator = 294,
    LangComptimeAddAssign = 295,
    LangComptimeSubAssign = 296,
    LangComptimeMulAssign = 297,
    LangComptimeDivAssign = 298,
    LangComptimeRemAssign = 299,

    // ── Compiler-Recognized Records, Enums, Effects & Aliases (300..=349) ───
    LangRangeEnd = 300,
    LangRange = 301,
    LangRangeInclusive = 302,
    LangRangeFrom = 303,
    LangRangeTo = 304,
    LangRangeToInclusive = 305,
    LangRangeFull = 306,
    LangSlice = 307,
    LangAsyncHandle = 308,
    LangAsyncScopeGuard = 309,
    LangAsyncRuntimeOps = 310,
    LangCallContext = 311,
    LangCallDescription = 312,
    LangCodeBinding = 313,
    LangExprCode = 314,
    LangCodeSeal = 315,
    LangPatternShape = 316,
    LangPatternSeal = 317,
    LangPatternInput = 318,
    LangMatchPreparation = 319,
    LangTuplePatternPrefix = 320,
    LangTuplePatternStart = 321,
    LangTuplePatternSlot = 322,
    LangCompileErr = 323,
    LangIirFunc = 324,
    LangIirSeal = 325,
    // LEGACY (Stage-0 only, scheduled for retirement): removed in Neo; kept
    // frozen here only until Stage-0 is retired.
    LangDefaultAllocator = 326,
    LangStackPoolReceipt = 327,
    LangNfArray = 330,
    LangNfTuple = 331,
    LangNfPointer = 332,
    LangNfOptional = 333,
    LangNfErrorQualified = 334,
    LangNfList = 335,

    // ── Compiler-Recognized Functions & Verification Contracts (350..=379) ──
    LangRuntimeAbort = 350,
    LangAsyncSpawnTask = 351,
    LangStackPoolVtableAcquire = 352,
    LangStackPoolVtableRelease = 353,
    LangCarriedView = 354,
    LangUnionView = 355,
    LangEmptyView = 356,
    LangSubView = 357,
    LangSeparated = 358,
    LangReachStatic = 359,
    LangReachSubset = 360,
    LangRepeatable = 361,
    LangNonescapingArgs = 362,
    LangReturnsOnly = 363,

    // Independent protocol identities, shared with Neo.
    LangComptimeListPatternView = 380,
    LangComptimeStableListPatternView = 381,
    LangComptimeListPatternViewEndless = 382,
    LangComptimeStableListPatternViewEndless = 383,
    LangComptimeRangePatternView = 384,
    LangComptimeStableRangePatternView = 385,
    LangComptimeConcatPatternView = 386,
    LangComptimeStableConcatPatternView = 387,
    LangComptimeMapPatternView = 388,
    LangComptimeStableMapPatternView = 389,
    LangComptimeStructPatternView = 390,
    LangComptimeStableStructPatternView = 391,
    LangComptimeVariantPatternView = 392,
    LangComptimeStableVariantPatternView = 393,
    LangComptimeVariadicCollector = 394,
    LangComptimeExtendedVariadicCollector = 395,
    LangComptimeTryVariadicCollector = 396,
    LangComptimeLiteralInto = 397,
    LangComptimeHash = 398,
    LangSpaceApply = 399,
}

impl BuiltinAttrId {
    /// Resolve a `.sym'builtin` symbol spelling into its closed `BuiltinAttrId`.
    pub fn from_builtin_sym(name: &str) -> Option<Self> {
        match name {
            // Host / comptime intrinsic families (1..=99)
            "host_intrinsic_scalar" => Some(Self::HostIntrinsicScalar),
            "host_intrinsic_memory" => Some(Self::HostIntrinsicMemory),
            "host_intrinsic_atomic" => Some(Self::HostIntrinsicAtomic),
            "host_intrinsic_control" => Some(Self::HostIntrinsicControl),
            "host_intrinsic_continuation" => Some(Self::HostIntrinsicContinuation),
            "comptime_intrinsic_scalar" => Some(Self::ComptimeIntrinsicScalar),
            "host_intrinsic_linux_system" => Some(Self::HostIntrinsicSystem),
            "host_intrinsic_x86" => Some(Self::HostIntrinsicX86),
            "host_intrinsic_aarch64" => Some(Self::HostIntrinsicAArch64),
            "host_intrinsic_llvm_simd" => Some(Self::HostIntrinsicLlvmSimd),

            // Resource & marker traits (200..=209)
            "lang_linear" => Some(Self::LangLinear),
            "lang_once" => Some(Self::LangOnce),
            "lang_clone" => Some(Self::LangClone),
            "lang_copy" => Some(Self::LangCopy),
            "lang_drop" => Some(Self::LangDrop),
            "lang_send" => Some(Self::LangSend),
            "lang_sync" => Some(Self::LangSync),
            "lang_default" => Some(Self::LangDefault),
            "lang_option_case" => Some(Self::LangOptionCase),

            // Pattern view traits (210..=229)
            "lang_list_pattern_view" => Some(Self::LangListPatternView),
            "lang_stable_list_pattern_view" => Some(Self::LangStableListPatternView),
            "lang_list_pattern_view_endless" => Some(Self::LangListPatternViewEndless),
            "lang_stable_list_pattern_view_endless" => Some(Self::LangStableListPatternViewEndless),
            "lang_range_pattern_view" => Some(Self::LangRangePatternView),
            "lang_stable_range_pattern_view" => Some(Self::LangStableRangePatternView),
            "lang_concat_pattern_view" => Some(Self::LangConcatPatternView),
            "lang_stable_concat_pattern_view" => Some(Self::LangStableConcatPatternView),
            "lang_map_pattern_view" => Some(Self::LangMapPatternView),
            "lang_stable_map_pattern_view" => Some(Self::LangStableMapPatternView),
            "lang_struct_pattern_view" => Some(Self::LangStructPatternView),
            "lang_stable_struct_pattern_view" => Some(Self::LangStableStructPatternView),
            "lang_variant_pattern_view" => Some(Self::LangVariantPatternView),
            "lang_stable_variant_pattern_view" => Some(Self::LangStableVariantPatternView),
            "lang_tuple_pattern_view" => Some(Self::LangTuplePatternView),
            "lang_stable_tuple_pattern_view" => Some(Self::LangStableTuplePatternView),

            // Capability, collector & memory-view traits (230..=249)
            "lang_handle_error" => Some(Self::LangHandleError),
            "lang_handle_effect" => Some(Self::LangHandleEffect),
            "lang_handle_capturing_effect" => Some(Self::LangHandleCapturingEffect),
            "lang_await" => Some(Self::LangAwait),
            "lang_async_runtime" => Some(Self::LangAsyncRuntime),
            "lang_implicit_passing" => Some(Self::LangImplicitPassing),
            "lang_variadic_collector" => Some(Self::LangVariadicCollector),
            "lang_extended_variadic_collector" => Some(Self::LangExtendedVariadicCollector),
            "lang_try_variadic_collector" => Some(Self::LangTryVariadicCollector),
            "lang_literal_into" => Some(Self::LangLiteralInto),
            "lang_stack_pool" => Some(Self::LangStackPool),
            "lang_as_cell" => Some(Self::LangAsCell),
            "lang_memory_view_trait" => Some(Self::LangMemoryViewTrait),
            "lang_as_range" => Some(Self::LangAsRange),

            // Operator, comparison, iteration & indexing traits (250..=279)
            "lang_eq" => Some(Self::LangEq),
            "lang_ord" => Some(Self::LangOrd),
            "lang_add" => Some(Self::LangAdd),
            "lang_sub" => Some(Self::LangSub),
            "lang_mul" => Some(Self::LangMul),
            "lang_div" => Some(Self::LangDiv),
            "lang_rem" => Some(Self::LangRem),
            "lang_lt" => Some(Self::LangLt),
            "lang_gt" => Some(Self::LangGt),
            "lang_neg" => Some(Self::LangNeg),
            "lang_not" => Some(Self::LangNot),
            "lang_implies" => Some(Self::LangImplies),
            "lang_index" => Some(Self::LangIndex),
            "lang_index_mut" => Some(Self::LangIndexMut),
            "lang_iterator" => Some(Self::LangIterator),
            "lang_into_iterator" => Some(Self::LangIntoIterator),
            "lang_add_assign" => Some(Self::LangAddAssign),
            "lang_sub_assign" => Some(Self::LangSubAssign),
            "lang_mul_assign" => Some(Self::LangMulAssign),
            "lang_div_assign" => Some(Self::LangDivAssign),
            "lang_rem_assign" => Some(Self::LangRemAssign),

            // Comptime traits (280..=299)
            "lang_comptime_eq" => Some(Self::LangComptimeEq),
            "lang_comptime_ord" => Some(Self::LangComptimeOrd),
            "lang_comptime_add" => Some(Self::LangComptimeAdd),
            "lang_comptime_sub" => Some(Self::LangComptimeSub),
            "lang_comptime_mul" => Some(Self::LangComptimeMul),
            "lang_comptime_div" => Some(Self::LangComptimeDiv),
            "lang_comptime_rem" => Some(Self::LangComptimeRem),
            "lang_comptime_lt" => Some(Self::LangComptimeLt),
            "lang_comptime_gt" => Some(Self::LangComptimeGt),
            "lang_comptime_neg" => Some(Self::LangComptimeNeg),
            "lang_comptime_not" => Some(Self::LangComptimeNot),
            "lang_comptime_implies" => Some(Self::LangComptimeImplies),
            "lang_comptime_index" => Some(Self::LangComptimeIndex),
            "lang_comptime_iterator" => Some(Self::LangComptimeIterator),
            "lang_comptime_into_iterator" => Some(Self::LangComptimeIntoIterator),
            "lang_comptime_add_assign" => Some(Self::LangComptimeAddAssign),
            "lang_comptime_sub_assign" => Some(Self::LangComptimeSubAssign),
            "lang_comptime_mul_assign" => Some(Self::LangComptimeMulAssign),
            "lang_comptime_div_assign" => Some(Self::LangComptimeDivAssign),
            "lang_comptime_rem_assign" => Some(Self::LangComptimeRemAssign),

            // Compiler-recognized records, enums, effects & aliases (300..=349)
            "lang_range_end" => Some(Self::LangRangeEnd),
            "lang_range" => Some(Self::LangRange),
            "lang_range_inclusive" => Some(Self::LangRangeInclusive),
            "lang_range_from" => Some(Self::LangRangeFrom),
            "lang_range_to" => Some(Self::LangRangeTo),
            "lang_range_to_inclusive" => Some(Self::LangRangeToInclusive),
            "lang_range_full" => Some(Self::LangRangeFull),
            "lang_slice" => Some(Self::LangSlice),
            "lang_async_handle" => Some(Self::LangAsyncHandle),
            "lang_async_scope_guard" => Some(Self::LangAsyncScopeGuard),
            "lang_async_runtime_ops" => Some(Self::LangAsyncRuntimeOps),
            "lang_call_context" => Some(Self::LangCallContext),
            "lang_call_description" => Some(Self::LangCallDescription),
            "lang_code_binding" => Some(Self::LangCodeBinding),
            "lang_expr_code" => Some(Self::LangExprCode),
            "lang_code_seal" => Some(Self::LangCodeSeal),
            "lang_pattern_shape" => Some(Self::LangPatternShape),
            "lang_pattern_seal" => Some(Self::LangPatternSeal),
            "lang_pattern_input" => Some(Self::LangPatternInput),
            "lang_match_preparation" => Some(Self::LangMatchPreparation),
            "lang_tuple_pattern_prefix" => Some(Self::LangTuplePatternPrefix),
            "lang_tuple_pattern_start" => Some(Self::LangTuplePatternStart),
            "lang_tuple_pattern_slot" => Some(Self::LangTuplePatternSlot),
            "lang_compile_err" => Some(Self::LangCompileErr),
            "lang_iir_func" => Some(Self::LangIirFunc),
            "lang_iir_seal" => Some(Self::LangIirSeal),
            "lang_default_allocator" => Some(Self::LangDefaultAllocator),
            "lang_stack_pool_receipt" => Some(Self::LangStackPoolReceipt),
            "lang_nf_array" => Some(Self::LangNfArray),
            "lang_nf_tuple" => Some(Self::LangNfTuple),
            "lang_nf_pointer" => Some(Self::LangNfPointer),
            "lang_nf_optional" => Some(Self::LangNfOptional),
            "lang_nf_error_qualified" => Some(Self::LangNfErrorQualified),
            "lang_nf_list" => Some(Self::LangNfList),

            // Functions & verification contracts (350..=379)
            "lang_runtime_abort" => Some(Self::LangRuntimeAbort),
            "lang_async_spawn_task" => Some(Self::LangAsyncSpawnTask),
            "lang_stack_pool_vtable_acquire" => Some(Self::LangStackPoolVtableAcquire),
            "lang_stack_pool_vtable_release" => Some(Self::LangStackPoolVtableRelease),
            "lang_carried_view" => Some(Self::LangCarriedView),
            "lang_union_view" => Some(Self::LangUnionView),
            "lang_empty_view" => Some(Self::LangEmptyView),
            "lang_sub_view" => Some(Self::LangSubView),
            "lang_separated" => Some(Self::LangSeparated),
            "lang_reach_static" => Some(Self::LangReachStatic),
            "lang_reach_subset" => Some(Self::LangReachSubset),
            "lang_repeatable" => Some(Self::LangRepeatable),
            "lang_nonescaping_args" => Some(Self::LangNonescapingArgs),
            "lang_returns_only" => Some(Self::LangReturnsOnly),

            "lang_comptime_list_pattern_view" => Some(Self::LangComptimeListPatternView),
            "lang_comptime_stable_list_pattern_view" => {
                Some(Self::LangComptimeStableListPatternView)
            }
            "lang_comptime_list_pattern_view_endless" => {
                Some(Self::LangComptimeListPatternViewEndless)
            }
            "lang_comptime_stable_list_pattern_view_endless" => {
                Some(Self::LangComptimeStableListPatternViewEndless)
            }
            "lang_comptime_range_pattern_view" => Some(Self::LangComptimeRangePatternView),
            "lang_comptime_stable_range_pattern_view" => {
                Some(Self::LangComptimeStableRangePatternView)
            }
            "lang_comptime_concat_pattern_view" => Some(Self::LangComptimeConcatPatternView),
            "lang_comptime_stable_concat_pattern_view" => {
                Some(Self::LangComptimeStableConcatPatternView)
            }
            "lang_comptime_map_pattern_view" => Some(Self::LangComptimeMapPatternView),
            "lang_comptime_stable_map_pattern_view" => Some(Self::LangComptimeStableMapPatternView),
            "lang_comptime_struct_pattern_view" => Some(Self::LangComptimeStructPatternView),
            "lang_comptime_stable_struct_pattern_view" => {
                Some(Self::LangComptimeStableStructPatternView)
            }
            "lang_comptime_variant_pattern_view" => Some(Self::LangComptimeVariantPatternView),
            "lang_comptime_stable_variant_pattern_view" => {
                Some(Self::LangComptimeStableVariantPatternView)
            }
            "lang_comptime_variadic_collector" => Some(Self::LangComptimeVariadicCollector),
            "lang_comptime_extended_variadic_collector" => {
                Some(Self::LangComptimeExtendedVariadicCollector)
            }
            "lang_comptime_try_variadic_collector" => Some(Self::LangComptimeTryVariadicCollector),
            "lang_comptime_literal_into" => Some(Self::LangComptimeLiteralInto),
            "lang_comptime_hash" => Some(Self::LangComptimeHash),
            "lang_space_apply" => Some(Self::LangSpaceApply),

            _ => None,
        }
    }

    /// Decode a persisted `u32` wire code back into `BuiltinAttrId`.
    pub const fn from_code(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::HostIntrinsicScalar),
            2 => Some(Self::HostIntrinsicMemory),
            3 => Some(Self::HostIntrinsicAtomic),
            4 => Some(Self::HostIntrinsicControl),
            5 => Some(Self::HostIntrinsicContinuation),
            6 => Some(Self::ComptimeIntrinsicScalar),
            7 => Some(Self::HostIntrinsicSystem),
            8 => Some(Self::HostIntrinsicX86),
            9 => Some(Self::HostIntrinsicAArch64),
            10 => Some(Self::HostIntrinsicLlvmSimd),

            200 => Some(Self::LangLinear),
            201 => Some(Self::LangOnce),
            202 => Some(Self::LangClone),
            203 => Some(Self::LangCopy),
            204 => Some(Self::LangDrop),
            205 => Some(Self::LangSend),
            206 => Some(Self::LangSync),
            207 => Some(Self::LangDefault),
            208 => Some(Self::LangOptionCase),

            210 => Some(Self::LangListPatternView),
            211 => Some(Self::LangStableListPatternView),
            212 => Some(Self::LangListPatternViewEndless),
            213 => Some(Self::LangStableListPatternViewEndless),
            214 => Some(Self::LangRangePatternView),
            215 => Some(Self::LangStableRangePatternView),
            216 => Some(Self::LangConcatPatternView),
            217 => Some(Self::LangStableConcatPatternView),
            218 => Some(Self::LangMapPatternView),
            219 => Some(Self::LangStableMapPatternView),
            220 => Some(Self::LangStructPatternView),
            221 => Some(Self::LangStableStructPatternView),
            222 => Some(Self::LangVariantPatternView),
            223 => Some(Self::LangStableVariantPatternView),
            224 => Some(Self::LangTuplePatternView),
            225 => Some(Self::LangStableTuplePatternView),

            230 => Some(Self::LangHandleError),
            231 => Some(Self::LangHandleEffect),
            232 => Some(Self::LangHandleCapturingEffect),
            233 => Some(Self::LangAwait),
            234 => Some(Self::LangAsyncRuntime),
            235 => Some(Self::LangImplicitPassing),
            236 => Some(Self::LangVariadicCollector),
            237 => Some(Self::LangExtendedVariadicCollector),
            238 => Some(Self::LangTryVariadicCollector),
            239 => Some(Self::LangLiteralInto),
            240 => Some(Self::LangStackPool),
            241 => Some(Self::LangAsCell),
            242 => Some(Self::LangMemoryViewTrait),
            243 => Some(Self::LangAsRange),

            250 => Some(Self::LangEq),
            251 => Some(Self::LangOrd),
            252 => Some(Self::LangAdd),
            253 => Some(Self::LangSub),
            254 => Some(Self::LangMul),
            255 => Some(Self::LangDiv),
            256 => Some(Self::LangRem),
            257 => Some(Self::LangLt),
            258 => Some(Self::LangGt),
            259 => Some(Self::LangNeg),
            260 => Some(Self::LangNot),
            261 => Some(Self::LangImplies),
            262 => Some(Self::LangIndex),
            263 => Some(Self::LangIndexMut),
            264 => Some(Self::LangIterator),
            265 => Some(Self::LangIntoIterator),
            266 => Some(Self::LangAddAssign),
            267 => Some(Self::LangSubAssign),
            268 => Some(Self::LangMulAssign),
            269 => Some(Self::LangDivAssign),
            270 => Some(Self::LangRemAssign),

            280 => Some(Self::LangComptimeEq),
            281 => Some(Self::LangComptimeOrd),
            282 => Some(Self::LangComptimeAdd),
            283 => Some(Self::LangComptimeSub),
            284 => Some(Self::LangComptimeMul),
            285 => Some(Self::LangComptimeDiv),
            286 => Some(Self::LangComptimeRem),
            287 => Some(Self::LangComptimeLt),
            288 => Some(Self::LangComptimeGt),
            289 => Some(Self::LangComptimeNeg),
            290 => Some(Self::LangComptimeNot),
            291 => Some(Self::LangComptimeImplies),
            292 => Some(Self::LangComptimeIndex),
            293 => Some(Self::LangComptimeIterator),
            294 => Some(Self::LangComptimeIntoIterator),
            295 => Some(Self::LangComptimeAddAssign),
            296 => Some(Self::LangComptimeSubAssign),
            297 => Some(Self::LangComptimeMulAssign),
            298 => Some(Self::LangComptimeDivAssign),
            299 => Some(Self::LangComptimeRemAssign),

            300 => Some(Self::LangRangeEnd),
            301 => Some(Self::LangRange),
            302 => Some(Self::LangRangeInclusive),
            303 => Some(Self::LangRangeFrom),
            304 => Some(Self::LangRangeTo),
            305 => Some(Self::LangRangeToInclusive),
            306 => Some(Self::LangRangeFull),
            307 => Some(Self::LangSlice),
            308 => Some(Self::LangAsyncHandle),
            309 => Some(Self::LangAsyncScopeGuard),
            310 => Some(Self::LangAsyncRuntimeOps),
            311 => Some(Self::LangCallContext),
            312 => Some(Self::LangCallDescription),
            313 => Some(Self::LangCodeBinding),
            314 => Some(Self::LangExprCode),
            315 => Some(Self::LangCodeSeal),
            316 => Some(Self::LangPatternShape),
            317 => Some(Self::LangPatternSeal),
            318 => Some(Self::LangPatternInput),
            319 => Some(Self::LangMatchPreparation),
            320 => Some(Self::LangTuplePatternPrefix),
            321 => Some(Self::LangTuplePatternStart),
            322 => Some(Self::LangTuplePatternSlot),
            323 => Some(Self::LangCompileErr),
            324 => Some(Self::LangIirFunc),
            325 => Some(Self::LangIirSeal),
            326 => Some(Self::LangDefaultAllocator),
            327 => Some(Self::LangStackPoolReceipt),
            330 => Some(Self::LangNfArray),
            331 => Some(Self::LangNfTuple),
            332 => Some(Self::LangNfPointer),
            333 => Some(Self::LangNfOptional),
            334 => Some(Self::LangNfErrorQualified),
            335 => Some(Self::LangNfList),

            350 => Some(Self::LangRuntimeAbort),
            351 => Some(Self::LangAsyncSpawnTask),
            352 => Some(Self::LangStackPoolVtableAcquire),
            353 => Some(Self::LangStackPoolVtableRelease),
            354 => Some(Self::LangCarriedView),
            355 => Some(Self::LangUnionView),
            356 => Some(Self::LangEmptyView),
            357 => Some(Self::LangSubView),
            358 => Some(Self::LangSeparated),
            359 => Some(Self::LangReachStatic),
            360 => Some(Self::LangReachSubset),
            361 => Some(Self::LangRepeatable),
            362 => Some(Self::LangNonescapingArgs),
            363 => Some(Self::LangReturnsOnly),

            380 => Some(Self::LangComptimeListPatternView),
            381 => Some(Self::LangComptimeStableListPatternView),
            382 => Some(Self::LangComptimeListPatternViewEndless),
            383 => Some(Self::LangComptimeStableListPatternViewEndless),
            384 => Some(Self::LangComptimeRangePatternView),
            385 => Some(Self::LangComptimeStableRangePatternView),
            386 => Some(Self::LangComptimeConcatPatternView),
            387 => Some(Self::LangComptimeStableConcatPatternView),
            388 => Some(Self::LangComptimeMapPatternView),
            389 => Some(Self::LangComptimeStableMapPatternView),
            390 => Some(Self::LangComptimeStructPatternView),
            391 => Some(Self::LangComptimeStableStructPatternView),
            392 => Some(Self::LangComptimeVariantPatternView),
            393 => Some(Self::LangComptimeStableVariantPatternView),
            394 => Some(Self::LangComptimeVariadicCollector),
            395 => Some(Self::LangComptimeExtendedVariadicCollector),
            396 => Some(Self::LangComptimeTryVariadicCollector),
            397 => Some(Self::LangComptimeLiteralInto),
            398 => Some(Self::LangComptimeHash),
            399 => Some(Self::LangSpaceApply),

            _ => None,
        }
    }

    /// Stable `u32` wire discriminant shared with `.flimg` and Neo.
    #[inline(always)]
    pub const fn code(self) -> u32 {
        self as u32
    }

    /// Whether this ID anchors a host or comptime intrinsic enum family (`1..=99`).
    #[inline(always)]
    pub const fn is_intrinsic_family(self) -> bool {
        (self as u32) < 100
    }

    /// Whether this ID anchors a compiler-recognized language item (`200..=399`).
    #[inline(always)]
    pub const fn is_language_item(self) -> bool {
        let c = self as u32;
        c >= 200 && c < 400
    }

    /// The kind of a protocol declaration is independent of its methods'
    /// execution stages. No pairing is inferred from another binding.
    pub const fn is_comptime_trait(self) -> bool {
        matches!(self.code(), 280..=299 | 380..=398)
    }

    /// Canonical host-pipeline family name for an intrinsic-family `BuiltinAttrId`.
    pub const fn intrinsic_family_name(self) -> Option<&'static str> {
        match self {
            Self::HostIntrinsicScalar | Self::ComptimeIntrinsicScalar => Some("Scalar"),
            Self::HostIntrinsicMemory => Some("Memory"),
            Self::HostIntrinsicAtomic => Some("Atomic"),
            Self::HostIntrinsicControl => Some("Control"),
            Self::HostIntrinsicContinuation => Some("Continuation"),
            Self::HostIntrinsicSystem => Some("System"),
            Self::HostIntrinsicX86 => Some("X86"),
            Self::HostIntrinsicAArch64 => Some("AArch64"),
            Self::HostIntrinsicLlvmSimd => Some("LlvmSimd"),
            _ => None,
        }
    }

    /// Whether this intrinsic-family ID is recognized by the comptime VM.
    #[inline(always)]
    pub const fn is_comptime_intrinsic_family(self) -> bool {
        matches!(
            self,
            Self::ComptimeIntrinsicScalar | Self::HostIntrinsicScalar
        )
    }

    /// Canonical `.sym'builtin` spelling for display/diagnostics.
    pub const fn sym_name(self) -> &'static str {
        match self {
            Self::HostIntrinsicScalar => "host_intrinsic_scalar",
            Self::HostIntrinsicMemory => "host_intrinsic_memory",
            Self::HostIntrinsicAtomic => "host_intrinsic_atomic",
            Self::HostIntrinsicControl => "host_intrinsic_control",
            Self::HostIntrinsicContinuation => "host_intrinsic_continuation",
            Self::ComptimeIntrinsicScalar => "comptime_intrinsic_scalar",
            Self::HostIntrinsicSystem => "host_intrinsic_linux_system",
            Self::HostIntrinsicX86 => "host_intrinsic_x86",
            Self::HostIntrinsicAArch64 => "host_intrinsic_aarch64",
            Self::HostIntrinsicLlvmSimd => "host_intrinsic_llvm_simd",
            Self::LangLinear => "lang_linear",
            Self::LangOnce => "lang_once",
            Self::LangClone => "lang_clone",
            Self::LangCopy => "lang_copy",
            Self::LangDrop => "lang_drop",
            Self::LangSend => "lang_send",
            Self::LangSync => "lang_sync",
            Self::LangDefault => "lang_default",
            Self::LangOptionCase => "lang_option_case",
            Self::LangListPatternView => "lang_list_pattern_view",
            Self::LangStableListPatternView => "lang_stable_list_pattern_view",
            Self::LangListPatternViewEndless => "lang_list_pattern_view_endless",
            Self::LangStableListPatternViewEndless => "lang_stable_list_pattern_view_endless",
            Self::LangRangePatternView => "lang_range_pattern_view",
            Self::LangStableRangePatternView => "lang_stable_range_pattern_view",
            Self::LangConcatPatternView => "lang_concat_pattern_view",
            Self::LangStableConcatPatternView => "lang_stable_concat_pattern_view",
            Self::LangMapPatternView => "lang_map_pattern_view",
            Self::LangStableMapPatternView => "lang_stable_map_pattern_view",
            Self::LangStructPatternView => "lang_struct_pattern_view",
            Self::LangStableStructPatternView => "lang_stable_struct_pattern_view",
            Self::LangVariantPatternView => "lang_variant_pattern_view",
            Self::LangStableVariantPatternView => "lang_stable_variant_pattern_view",
            Self::LangTuplePatternView => "lang_tuple_pattern_view",
            Self::LangStableTuplePatternView => "lang_stable_tuple_pattern_view",
            Self::LangHandleError => "lang_handle_error",
            Self::LangHandleEffect => "lang_handle_effect",
            Self::LangHandleCapturingEffect => "lang_handle_capturing_effect",
            Self::LangAwait => "lang_await",
            Self::LangAsyncRuntime => "lang_async_runtime",
            Self::LangImplicitPassing => "lang_implicit_passing",
            Self::LangVariadicCollector => "lang_variadic_collector",
            Self::LangExtendedVariadicCollector => "lang_extended_variadic_collector",
            Self::LangTryVariadicCollector => "lang_try_variadic_collector",
            Self::LangLiteralInto => "lang_literal_into",
            Self::LangStackPool => "lang_stack_pool",
            Self::LangAsCell => "lang_as_cell",
            Self::LangMemoryViewTrait => "lang_memory_view_trait",
            Self::LangAsRange => "lang_as_range",
            Self::LangEq => "lang_eq",
            Self::LangOrd => "lang_ord",
            Self::LangAdd => "lang_add",
            Self::LangSub => "lang_sub",
            Self::LangMul => "lang_mul",
            Self::LangDiv => "lang_div",
            Self::LangRem => "lang_rem",
            Self::LangLt => "lang_lt",
            Self::LangGt => "lang_gt",
            Self::LangNeg => "lang_neg",
            Self::LangNot => "lang_not",
            Self::LangImplies => "lang_implies",
            Self::LangIndex => "lang_index",
            Self::LangIndexMut => "lang_index_mut",
            Self::LangIterator => "lang_iterator",
            Self::LangIntoIterator => "lang_into_iterator",
            Self::LangAddAssign => "lang_add_assign",
            Self::LangSubAssign => "lang_sub_assign",
            Self::LangMulAssign => "lang_mul_assign",
            Self::LangDivAssign => "lang_div_assign",
            Self::LangRemAssign => "lang_rem_assign",
            Self::LangComptimeEq => "lang_comptime_eq",
            Self::LangComptimeOrd => "lang_comptime_ord",
            Self::LangComptimeAdd => "lang_comptime_add",
            Self::LangComptimeSub => "lang_comptime_sub",
            Self::LangComptimeMul => "lang_comptime_mul",
            Self::LangComptimeDiv => "lang_comptime_div",
            Self::LangComptimeRem => "lang_comptime_rem",
            Self::LangComptimeLt => "lang_comptime_lt",
            Self::LangComptimeGt => "lang_comptime_gt",
            Self::LangComptimeNeg => "lang_comptime_neg",
            Self::LangComptimeNot => "lang_comptime_not",
            Self::LangComptimeImplies => "lang_comptime_implies",
            Self::LangComptimeIndex => "lang_comptime_index",
            Self::LangComptimeIterator => "lang_comptime_iterator",
            Self::LangComptimeIntoIterator => "lang_comptime_into_iterator",
            Self::LangComptimeAddAssign => "lang_comptime_add_assign",
            Self::LangComptimeSubAssign => "lang_comptime_sub_assign",
            Self::LangComptimeMulAssign => "lang_comptime_mul_assign",
            Self::LangComptimeDivAssign => "lang_comptime_div_assign",
            Self::LangComptimeRemAssign => "lang_comptime_rem_assign",
            Self::LangRangeEnd => "lang_range_end",
            Self::LangRange => "lang_range",
            Self::LangRangeInclusive => "lang_range_inclusive",
            Self::LangRangeFrom => "lang_range_from",
            Self::LangRangeTo => "lang_range_to",
            Self::LangRangeToInclusive => "lang_range_to_inclusive",
            Self::LangRangeFull => "lang_range_full",
            Self::LangSlice => "lang_slice",
            Self::LangAsyncHandle => "lang_async_handle",
            Self::LangAsyncScopeGuard => "lang_async_scope_guard",
            Self::LangAsyncRuntimeOps => "lang_async_runtime_ops",
            Self::LangCallContext => "lang_call_context",
            Self::LangCallDescription => "lang_call_description",
            Self::LangCodeBinding => "lang_code_binding",
            Self::LangExprCode => "lang_expr_code",
            Self::LangCodeSeal => "lang_code_seal",
            Self::LangPatternShape => "lang_pattern_shape",
            Self::LangPatternSeal => "lang_pattern_seal",
            Self::LangPatternInput => "lang_pattern_input",
            Self::LangMatchPreparation => "lang_match_preparation",
            Self::LangTuplePatternPrefix => "lang_tuple_pattern_prefix",
            Self::LangTuplePatternStart => "lang_tuple_pattern_start",
            Self::LangTuplePatternSlot => "lang_tuple_pattern_slot",
            Self::LangCompileErr => "lang_compile_err",
            Self::LangIirFunc => "lang_iir_func",
            Self::LangIirSeal => "lang_iir_seal",
            Self::LangDefaultAllocator => "lang_default_allocator",
            Self::LangStackPoolReceipt => "lang_stack_pool_receipt",
            Self::LangNfArray => "lang_nf_array",
            Self::LangNfTuple => "lang_nf_tuple",
            Self::LangNfPointer => "lang_nf_pointer",
            Self::LangNfOptional => "lang_nf_optional",
            Self::LangNfErrorQualified => "lang_nf_error_qualified",
            Self::LangNfList => "lang_nf_list",
            Self::LangRuntimeAbort => "lang_runtime_abort",
            Self::LangAsyncSpawnTask => "lang_async_spawn_task",
            Self::LangStackPoolVtableAcquire => "lang_stack_pool_vtable_acquire",
            Self::LangStackPoolVtableRelease => "lang_stack_pool_vtable_release",
            Self::LangCarriedView => "lang_carried_view",
            Self::LangUnionView => "lang_union_view",
            Self::LangEmptyView => "lang_empty_view",
            Self::LangSubView => "lang_sub_view",
            Self::LangSeparated => "lang_separated",
            Self::LangReachStatic => "lang_reach_static",
            Self::LangReachSubset => "lang_reach_subset",
            Self::LangRepeatable => "lang_repeatable",
            Self::LangNonescapingArgs => "lang_nonescaping_args",
            Self::LangReturnsOnly => "lang_returns_only",

            Self::LangComptimeListPatternView => "lang_comptime_list_pattern_view",
            Self::LangComptimeStableListPatternView => "lang_comptime_stable_list_pattern_view",
            Self::LangComptimeListPatternViewEndless => "lang_comptime_list_pattern_view_endless",
            Self::LangComptimeStableListPatternViewEndless => {
                "lang_comptime_stable_list_pattern_view_endless"
            }
            Self::LangComptimeRangePatternView => "lang_comptime_range_pattern_view",
            Self::LangComptimeStableRangePatternView => "lang_comptime_stable_range_pattern_view",
            Self::LangComptimeConcatPatternView => "lang_comptime_concat_pattern_view",
            Self::LangComptimeStableConcatPatternView => "lang_comptime_stable_concat_pattern_view",
            Self::LangComptimeMapPatternView => "lang_comptime_map_pattern_view",
            Self::LangComptimeStableMapPatternView => "lang_comptime_stable_map_pattern_view",
            Self::LangComptimeStructPatternView => "lang_comptime_struct_pattern_view",
            Self::LangComptimeStableStructPatternView => "lang_comptime_stable_struct_pattern_view",
            Self::LangComptimeVariantPatternView => "lang_comptime_variant_pattern_view",
            Self::LangComptimeStableVariantPatternView => {
                "lang_comptime_stable_variant_pattern_view"
            }
            Self::LangComptimeVariadicCollector => "lang_comptime_variadic_collector",
            Self::LangComptimeExtendedVariadicCollector => {
                "lang_comptime_extended_variadic_collector"
            }
            Self::LangComptimeTryVariadicCollector => "lang_comptime_try_variadic_collector",
            Self::LangComptimeLiteralInto => "lang_comptime_literal_into",
            Self::LangComptimeHash => "lang_comptime_hash",
            Self::LangSpaceApply => "lang_space_apply",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BuiltinAttrId;

    #[test]
    fn independent_protocol_ids_round_trip_across_image_boundaries() {
        for code in 380..=399 {
            let id = BuiltinAttrId::from_code(code).unwrap();
            assert_eq!(id.code(), code);
            assert_eq!(BuiltinAttrId::from_builtin_sym(id.sym_name()), Some(id));
            assert_eq!(id.is_comptime_trait(), code != 399);
        }
        assert!(!BuiltinAttrId::LangListPatternView.is_comptime_trait());
        assert_eq!(
            BuiltinAttrId::from_builtin_sym("ComptimeListPatternView"),
            None
        );
        assert_eq!(BuiltinAttrId::from_builtin_sym("lang_comptime_phase"), None);
    }
}

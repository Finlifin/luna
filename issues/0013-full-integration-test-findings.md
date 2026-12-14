# Issue 0013: 全量集成测试报告与缺陷清单（`dev@2ca2769f`）

- **测试基线**：`dev@2ca2769f`（已合入 `codex/flurry-coherence-check`、`ordered_map`/`binary_kit`/`unicode_kit` 与 `feat/op-postfix`；未包含 Codex 在途 `tmp/boot-*` 后续提交）
- **测试时间**：2026-12-13
- **状态更新（2026-12-14）**：`dev@658852fd` 已修复一次性仿射闭包（`%c fn`）单调用移动消费、传递性多次调用传播、`Linear` 捕获守卫及 slot-0 `fn_ptr` 零开销防二次析构；`dev@990f1bc4` 修复 `pure fn` 局部多跳指针纯度、CMTT 循环单洞链与 `Self` 运行时依赖环境传播。
- **构建产物**：`cargo build --release -p luna`（0 错误、0 警告）

---

## 一、全量测试总览

| 测试域 | 命令 / 范围 | 通过 | 失败 | 忽略 / 其他 | 备注 |
|---|---|---|---|---|---|
| 26 个非 `luna` 编译器 crate | `RUST_MIN_STACK=16777216 cargo test --workspace --exclude luna --no-fail-fast` | **693** | **1** | 3 ignored | 仅 `parse::closure_types` 基线失败 |
| 25 个 `luna` release 测试目标 | `RUST_MIN_STACK=16777216 cargo test -p luna --release --no-fail-fast` | **179** | **6** | 0 | 含 `fcu_async_1m_bench_e2e`（1M 并发通过）与 `fcu_continuations_e2e`（14/14，0-TLS 通过） |
| 53 个 Flurry 包（`packages/*`） | `luna test --sysroot library --cache-dir <shared/cold>` | **29** | **23** | **1 warm-only** (`web_kit`) | 29 全绿，1 热缓存失败/冷缓存通过，23 冷热均失败 |
| 对抗测试集（`advtest.py`） | `advtest.py run --binary target/release/luna --sysroot library -j 4` | **679 PASS + 32 XPASS** | **7** | 0 ERROR | 6 例为 `sysroot: none` 加载旧冻结库，1 例为旧 `<<` 拒绝断言；无新增编译器回归 |

---

## 二、编译器缺陷清单（按严重度与子系统分类）

### P0 — 后端 LLVM 代码生成与 IR 验证失败

#### `INT-01`：`f64 <= 0.0` 生成整数比较指令 `icmp sle double` 导致 LLVM 验证失败
- **影响范围**：`packages/prng`（`packages/prng/src/effects.fl:73,84,90`、`packages/prng/src/distributions.fl:59,86,96,133`）
- **复现命令**：`target/release/luna test --sysroot library packages/prng`
- **报错**：
  ```text
  CGU `pkg6_mod3_s0` direct LLVM-C emission failed:
  LLVM module verification failed (pre-opt): Invalid operand types for ICmp instruction
    %ibin = icmp sle double %load_3, 0.000000e+00
  ```
- **初步定位**：浮点比较（尤其操作数来自效应计算或特定降码路径时）未走 `fcmp`，误发射了整数 `icmp sle`。

#### `INT-02`：IIR 间接调用目标退化为 `RawIirOp(0) / DomainMarker(Any)` 导致 CGU 发射拒绝
- **影响范围**：`packages/slot_map`（`slot_map_custom_arena_and_fixed_buffer_allocators`）
- **复现命令**：`target/release/luna test --sysroot library packages/slot_map`
- **报错**：
  ```text
  CGU `pkg6_tests_s0` direct LLVM-C emission failed:
  (emit-error malformed-unit "indirect call in `slot_map.$test$263$2309$slot_map_custom_arena_and_fixed_buffer_allocators` ... has non-callable callee (op=RawIirOp(0), ty=DomainMarker(Any), ret_ty=DomainMarker(Any))")
  ```

---

### P0 — FCU IIR 降码未收敛 / 控制流非法目标

#### `INT-03`：泛型或 `DeferredErrorResult` 场景残留未求值 `pending-comptime-computation`
- **影响范围（4 个包）**：
  - `packages/bloom_filter`：`std.load_unaligned` — `(iir-error pending-comptime-computation "local[2]" (kind ComptimeCall))`
  - `packages/math_linalg`：`std.zero` — `(iir-error pending-comptime-computation "inst[0].ty" (kind ComptimeCall))`
  - `packages/lru_cache`：`lru_affine_drop_strings_and_effectful_evict` — `(iir-error pending-comptime-computation "inst[127].ty" (kind DeferredErrorResult))`
  - `packages/expr_parser`：`pratt_algebraic_effect_diagnostic_error_recovery` — `(iir-error pending-comptime-computation "local[6]" (kind DeferredErrorResult))`
- **复现命令**：`target/release/luna test --sysroot library packages/<pkg>`

#### `INT-04`：`into_iter` / 迭代析构路径 IIR 降码产生 `invalid-loop-target (label 0)`
- **影响范围（2 个包）**：
  - `packages/small_vec`：`small_vec_into_iter_and_into_vec` — `(iir-error invalid-loop-target (inst 151) (label 0))`
  - `packages/thin_vec`：`thin_vec_with_capacity_alignment_and_iter_drop` — `(iir-error invalid-loop-target (inst 178) (label 0))`
- **复现命令**：`target/release/luna test --sysroot library packages/small_vec`

#### `INT-05`：`builtin.bits` 返回类型在 IIR 降码时残留 `unresolved-rigid`（`comptime-value`）
- **影响范围**：`packages/simd`
- **复现命令**：`target/release/luna test --sysroot library packages/simd`
- **报错**：`fcu_iir lowering failed for builtin.bits: (iir-error unresolved-rigid "return_ty" (decl 5212162) (sort comptime-value))`

---

### P0 — 跨包热缓存（FLIMG）导出污染

#### `INT-06`：共享热缓存导致 `web_kit` 编译依赖 `json_kit_neo` 时丢失 `fast_num` 导入符号
- **影响范围**：`packages/web_kit`（冷缓存 3/3 PASS；在同一 `--cache-dir` 先跑完 `fast_num` / `json_kit_neo` 再跑 `web_kit` 时 FAIL）
- **报错**：`packages/json_kit_neo/src/{reader,writer}.fl` 报 `[E2201] unresolved identifier parse_int_raw / parse_f64_raw / write_num_raw`
- **复现方式**：使用同一 `--cache-dir` 依次运行 `luna test`：`fast_num` → `json_kit_neo` → `web_kit`。

---

### P1 — 泛型特化、类型推导与方法接收者

#### `INT-07`：运行时依赖 `ArenaAllocator` 容器跨函数特化出现名义类型身份失配
- **影响范围（3 个包）**：
  - `packages/bitset`：`failed to specialize bitset.from_bitset with 4 type arg(s): type mismatch: expected *BitSet<ArenaAllocator, _> (type #...), found *BitSet<ArenaAllocator, _>`
  - `packages/semver_kit`：`failed to specialize semver_kit.resolve_best_owned with 4 type arg(s): type mismatch: expected Slice<Version<ArenaAllocator, _>>, found ...`
  - `packages/toml_cfg`：`failed to specialize toml_cfg.merge_from with 4 type arg(s): type mismatch: expected *TomlDoc<ArenaAllocator, _>, found ...`
- **说明**：三者共同特征为带自定义运行时依赖 `ArenaAllocator` 参数的容器类型在单态化/特化边界出现不同 `TermId` 身份不相等。

#### `INT-08`：泛型结构体指针字段调用 `write_ptr` 时接收者类型参数替换错位（`E2202`）
- **影响范围**：`luna::fcu_diagnostics_e2e::writing_pointer_and_optional_pointer_struct_fields_works_natively`（`compiler/luna/tests/fcu_diagnostics_e2e.rs:903`）
- **报错**：在 `impl GenericCursor<T>` 中调用 `self.end.write_ptr(p)`（`self.end: **T`, `p: *T`）时，报 `expected T, found *T`（`write_ptr` 的 `T` 被绑定成了外层 `GenericCursor` 的 `T` 而非 `*T`）。

---

### P1 — 内存视图可达性、效应重入与仿射闭包校验

#### `INT-09`：公开方法转发带投影可达性的调用触发 `E7304`（`json_kit` 全链受阻）
- **影响范围**：
  - `packages/json_kit`（`packages/json_kit/src/scanner.fl:464-468`）
  - 连带导致 4 个 `luna` E2E 失败：`fcu_build_test_e2e::json_kit_tests_native`、`fcu_build_test_e2e::complex_flurry_native`、`fcu_sysroot_e2e::test_2_real_json_kit`、`fcu_sysroot_e2e::test_3_real_complex_json_bench_cold_warm_and_determinism`
- **报错**：`pub fn peek_token(*self) -> &self.input.* !JsonErr JsonToken` 调用 `self.next_token()`（同样返回 `&self.input.*`）并恢复 `self.pos.*` 后返回 `res`，被 `E7304` 判为依赖 `&self` 而非 `&self.input.*`。
- **说明**：需核对 `fcu_verify` 投影可达性跨调用传播是否把子投影 `&self.input.*` 粗化回了根参数 `&self`。

#### `INT-10`：效应重入测试多报一次 `E7302`（已知基线）
- **影响范围**：`luna::fcu_diagnostics_e2e::memory_effects_and_reachability_diagnostics_have_human_names_spans_and_suggestions`（`compiler/luna/tests/fcu_diagnostics_e2e.rs:1747`）
- **现象**：`effect_reentrancy_e7302.fl` 预期 1 次 `E7302`，实际在被调用函数内与处理器调用点共报告 2 次 `E7302`（与 `codex/flurry-coherence-check@5d4cf8b8` 交接说明一致）。

#### `INT-11`：仿射闭包传入多次可调用参数被 `E7401` 拒绝 / `E7302` 视图失效
- **影响范围（3 个包）**：
  - `packages/btree`：`E7401` + 多处 `E7302`（`parent`/`key`/`hi`/`lo` 视图失效）
  - `packages/cli_kit`：多处 `E7401`
  - `packages/observability`：`packages/observability/src/tracer.fl:267` `self.spans.with_ref(idx, |s| ...)` 报 `E7401`
- **说明**：需分别确认是容器 `with_ref` 等高阶接口缺少 `%once` 标注，还是 `fcu_verify` 对闭包捕获消费的判定过严。

#### `INT-12`：解析器未拒绝旧闭包前缀语法 `^C fn() -> T`（既有基线）
- **影响范围**：`parse::closure_types::malformed_environment_bindings_and_missing_bodies_are_rejected`（`compiler/parse/tests/closure_types.rs:81`）
- **复现命令**：`cargo test -p parse --test closure_types`
- **现象**：`parse("^C fn() -> T")` 返回 `Ok` 且节点非空（在 `feat/op-postfix` 合入前已存在）。

---

### P2 — 运行时测试失败（编译通过，执行 `exit -1`）

#### `INT-13`：4 个标准生态包编译通过但原生测试执行失败（`exit -1`）
- `packages/codec_base`（9/10 通过）：`encoding_wire_protocol_and_arena_allocator` FAILED (`exit -1`)
- `packages/crypto_hash`（5/7 通过）：`blake3_official_single_chunk_vectors`、`blake3_official_multichunk_and_xof_vectors` FAILED (`exit -1`)（SHA-256 / SHA-512 / HMAC / HKDF 均通过）
- `packages/lz_compress`（1/6 通过）：`lz4_block_*`、`lz4_security_*`、`lzss_*`、`packbits_*`、`compression_tier2_*` FAILED (`exit -1`)（仅 `delta_zigzag_varint_*` 通过）
- `packages/regex_engine`（7/8 通过）：`regex_quantifiers_greedy_lazy_and_braces` FAILED (`exit -1`)
- **说明**：需进一步排查是近期运算符/ABI 改动影响（如位运算/切片/Arena 分配）还是包内既有回归。

---

### P2 — 生态包与旧测试资产待适配语言演进

#### `INT-14`：`packages/diagnostic` 仍使用已移除的 `+%=` 复合赋值运算符
- **位置**：`packages/diagnostic/src/style.fl:177`（`self.state[i].* +%= delta;`）
- **报错**：`[E2005] infix '+' requires whitespace on both sides`
- **修复方向**：按 `feat/op-postfix` 规范改为 `self.state[i].* = self.state[i].* +% delta;`。

#### `INT-15`：`packages/chrono_kit` 在 comptime 上下文调用运行期函数（`E2503`）
- **报错**：`[E2503] cannot call runtime function is_leap_year / to_epoch_days from comptime context`
- **修复方向**：为对应纯工具函数补齐 `comptime` 阶段可用性（或 `pure comptime` 版本）。

#### `INT-16`：`packages/silver_raster` 访问已变更的 `SoaTupleVec.len` 字段（`E2266`）
- **报错**：`[E2266] no field len on type SoaTupleVec<...>`（需同步 `soa_kit` 当前 API）。

#### `INT-17`：`tmp/json_bench/complex/flurry` 与 `tmp/adversarial` 冻结资产过时
- `tmp/json_bench/complex/flurry/src/main.fl:91` 仍使用旧写法 `builtin.mem.raw_ptr<T>(...)`（`E2267`）及未定义 `bchk`（`E2201`），影响 `fcu_build_test_e2e::complex_flurry_native` 与 `fcu_sysroot_e2e::test_3_real_complex_json_bench_cold_warm_and_determinism`。
- `tmp/adversarial/library` 冻结于 `dev@36671795`（早于 `feat/op-postfix` 移除 `ComptimeConcat`），导致 6 个 `sysroot: none` 用例（`backend/001,003,004,005,010`、`regression/001`）失败；`comptime/012-shift-operator-rejected` 仍期望旧错误文本 `'not an operator'`（现 `<<` 为合法移位运算符，并正确报出溢出）。刷新快照并更新该 1 例预期即可恢复 718/718。

---

## 三、修复进展与复验结果（2026-12-13）

**`INT-01` ~ `INT-16` 全部修复并完成全量复验**（通过 `development/cargo.py` 严格内存熔断 harness 串行验证）：

### 修复摘要
- **`INT-01`（`prng` `icmp sle double`）**：`compiler/fcu_iir/src/llvm_emit.rs` 在 `is_float_term` / `is_unsigned_term` / `IntBinary` / `ScalarCmp` 中剥离 `TermData::Computation`；`compiler/fcu_elab/src/exprs.rs` 对 `Let` 绑定剥离 `Computation`。
- **`INT-02`（`slot_map` 间接调用 `RawIirOp(0)`）**：`compiler/fcu_elab/src/exprs.rs` 展开关联常量/静态路径的 `TypeAlias` 基声明（如 `DefaultAllocator.default`）并将非标量 `<`/`<=`/`>`/`>=` 经由 `Ord` 分派。
- **`INT-03`（4 包 `pending-comptime-computation`）**：`compiler/fcu_elab/src/sigs.rs` 规范化替换后的 `TypeAlias`/`ComptimeCall`/`DeferredErrorResult`/`Computation`/`Tuple`/`NormalForm` 并扁平化嵌套 `ErrorResult`；`compiler/fcu_iir/src/lower.rs` 扩展 `apply_alloc_err_policy`（递归穿过 `ErrorResult.result`/`Optional`/`Tuple`）与 `match_template`；`exprs.rs` 防止外层 trait `impl` 遮蔽固有方法。
- **`INT-04`（`small_vec` / `thin_vec`）**：编译器侧修复 `for` + `Iterator.iterate` + `break` 的 `invalid-loop-target (label 0)`、`impl use` 挂载与 `lower.rs` `rigid_type_params`；包侧补全 `packages/small_vec` 与 `packages/thin_vec` 中 64 处 `slot_address<T>(...)` 缺失的类型实参、`small_vec` `matches` 析构作用域与 `thin_vec` 运行期 `static EMPTY_SENTINEL_HEADER`。
- **`INT-05`（`simd` `builtin.bits` `unresolved-rigid`）**：`sigs.rs` 支持 `eval_type_expr` 范围表达式、`CodeGenerator` 关联类型闭合约简（并对 `Trait` 默认关联类型仅在全具体实参时求值，保护 `VariadicCollector.Tmp<S>` 可覆写语义）；`exprs.rs` 支持位打包结构体转换并保留安全模式下受限值域（如 `char` / 非穷尽枚举）的 `unsafe` 门禁（`types/133` 通过）、支持 `SpaceApply` 传参、名义类型一元 `-` 与 `Tuple` 规范化。
- **`INT-06`（跨包热缓存 `web_kit` / `silver_gui`）**：`compiler/fcu/src/flimg.rs`（格式升级 2 → 3）、`compiler/fcu_elab/src/flimg_codec.rs`、`compiler/luna/src/fcu_driver.rs` 改为存储包相对 `DefId` 偏移并在挂载时重基址、移除 merkle key 中的 `resolution_id`，同时在 `FSM3` 中持久化 `synth_methods` / `external_link_names`（一并修复 `silver_text` `DynamicLink` 热缓存缺符号问题）；`compiler/fcu_iir/src/cgu.rs` 提升 `COMPILER_CODEGEN_ABI_VERSION` 至 `8` 同步失效旧 `.flobj` 与 `libflurry_deps_*.so`。
- **`INT-07`（`bitset` / `semver_kit` / `toml_cfg` / `btree` / `cli_kit` / `observability` 运行时依赖 `ArenaAllocator` 特化）**：`exprs.rs` + `executor.rs` 在调用、闭包捕获、间接调用与参数期望类型中完整保留 `RuntimeEnvId` 与 `ENV_PARAM` 捕获，修正闭包参数 `LocalSlotFlags::PARAM | IMMUTABLE` 标记；`fcu_tyres/src/unify.rs` 仅比对实际引用的 `Sort::Runtime` 洞原子；`ingest.rs` 接入包内 `impl use` 规范挂载。
- **`INT-08`（`GenericCursor<T>` `write_ptr` `E2202`）**：`exprs.rs` `adapt_method_receiver_for_subject` 相对 `matched_subject_ty` 计算 `self_ptr_delta`。
- **`INT-09`（`json_kit` `peek_token` `E7304`）**：`compiler/fcu/src/decl_table.rs` 扩展 `SignatureGuarantee::ReachDeref(u32, &[u32])`（tag 7 / tag 11），`sigs.rs` 与 `fcu_verify/src/{codec,memory_effects}.rs` 保留解引用投影字段路径（`Projection::DerefPath`），跨调用不再将 `&self.input.*` 粗化为 `&self`。
- **`INT-10`（`effect_reentrancy_e7302` 双重 `E7302`）**：`compiler/fcu_verify/src/memory_effects.rs` 将未处理不纯效应对 `Param` 的推测性失效限定在非私有边界，同时保留全局静态失效与 `EffectHandle` 精确重入检查（对抗探针 `196`/`208`/`222`/`223` 全部维持拒绝）。
- **`INT-11`（`btree` / `cli_kit` / `observability` `E7401` / `E7302`）**：`compiler/fcu_verify/src/{provider,driver,scc,memory_effects}.rs` 对具体非 `TraitMethod` 被调函数（如 `Vec.with_ref`）按已发布 `FnVerificationSummary` 细化 `CALLABLE_MULTI`（保留 `TraitMethod`/不透明回调保守多调用，探针 `239`/`241` 维持拒绝），并在 `types_directly_may_alias` 中加入有限类型出现检查；`packages/btree/src/{btree_map,btree_set}.fl` 补齐真实的 `requires separated(...)` 契约。
- **`INT-12`（`parse::closure_types`）**：更新 `compiler/parse/tests/closure_types.rs` 对 `^C fn() -> T` 的过时断言（自 `434aaf0c` 起为函数类型属性前缀 `NodeKind::Attribute`，而非 `ClosureQualifiedType`）。
- **`INT-13`（4 包运行时 `exit -1` — 全部确认并修复为编译器缺陷）**：
  - `codec_base`：`exprs.rs` 修复 `.as(Trait).method` 丢失具名 `quote .allocator` 子句与运行时环境；
  - `crypto_hash`：`llvm_emit.rs` 修复 `try_integer_convert` 读取 `?DstInt` 外壳而非载荷无符号性；
  - `lz_compress`：`lower.rs` 修复 `!DecideAllocErr(allocator) !DomainErr T` 错降为 `void` 返回；
  - `regex_engine`：`exprs.rs` 修复期望 `!E Tuple<..., ?T>` 下元组字面量元素遗漏 `OptionalPresent` 强制转换。
- **`INT-14`（`diagnostic`）**：`packages/diagnostic/src/style.fl:177` 迁移 `+%=` → `= ... +%`。
- **`INT-15`（`chrono_kit`）**：`compiler/fcu_elab/src/impl_scope.rs` 与 `exprs.rs` 在 comptime 上下文优先按阶段选择固有方法，避免运行期固有方法遮蔽 `comptime impl` trait 方法。
- **`INT-16`（`silver_raster` / `soa_kit`）**：`compiler/fcu/src/tables.rs` 修复 `build_static_swiss_table` 线性探测与 `probe_swiss_ctrl` 三角探测不一致导致的静默丢键缺陷，并新增多组溢出单元测试。

### 复验结果
- **26 个非 `luna` 编译器 crate**：**695 PASS / 0 FAIL / 3 ignored**（`development/cargo.py`）。
- **25 个 `luna` release E2E 目标**：**183 PASS / 2 FAIL**（仅余 `INT-17` 未跟踪旧基准 `tmp/json_bench/complex/flurry` 导致的 `complex_flurry_native` 与 `test_3_real_complex_json_bench_cold_warm_and_determinism`；`fcu_diagnostics_e2e` 12/12、`fcu_contract_parity_e2e` 32/32、`fcu_continuations_e2e` 14/14、`fcu_build_test_e2e::json_kit_tests_native` 30/30、`soa_kit_tests_native` 10/10、`test_2_real_json_kit` 全部通过）。
- **全部 53 个 Flurry 包（`packages/*`，单共享热缓存）**：**53/53 PASS（0 热缓存失败，0 真实失败）**。
- **718 例对抗测试集（`advtest.py`）**：**679 PASS + 32 XPASS / 7 FAIL / 0 ERROR**（仅余 `INT-17` 6 例旧冻结 `tmp/adversarial/library` + 1 例旧 `<<` 拒绝断言；无新增回归，`types/133-packed-bit-char-safe-cast-reject` 复测通过）。

### 剩余后续项
- **`INT-17`**：未跟踪资产 `tmp/json_bench/complex/flurry` 与 `tmp/adversarial/library` 冻结快照待按需刷新。
- **后续验证器细化项**：`compiler/fcu_verify/src/affine_cleanup.rs:1555,1854-1879` 对单次调用泛型 `^C fn` 参数（如 `Vec.with_ref`）在调用点未标记参数为 moved，若调用方以 move 捕获仿射值传入此类回调，需跟进避免双重释放风险。

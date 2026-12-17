# luna（纯 Flurry 自举编译器）

`compiler-neo/` 是纯 Flurry（`.fl`）实现的自举编译器 **`luna`** 工作区，当前由 Stage-0 Rust `luna` 构建与验证。所有核心包拓扑、DOD 数据结构、Trait / 代数效应 / Pattern View / Allocator 契约与公开 API 已直接沉淀在各包源码与头部 `{- ... -}` 契约注释中，并经 Stage-0 `luna` 静态类型检查与原生测试验证。

## 17 包严格无环依赖图（DAG）

```text
Layer 0 — 公共底座
  base (luna_base)
    OptionCase IDs / 1+31 DiskHandle / ItemRelSpan / StringPool / FnModifiers / OpPostfix
    Digest128 & Digest256 / CompilerDiag / emit_diag & spend_fuel & AmbientBuild(direct_passing)

Layer 1 — 无损前端（编译器 / fmt / lsp / manifest 共用）
  lex (luna_lex)           -> base
  syntax (luna_syntax)     -> base, lex            (SoA AstTree + StableVariantPatternView + Stage-3/4)
  fmt (luna_fmt)           -> base, lex, syntax    (无损格式化 + --% 指令 + 自验证，零中后端依赖)
  resolve (luna_resolve)   -> base, lex, syntax    (package.fl/umbrella + ExportSlot + 负依赖 + 宏钩子)
  hir (luna_hir)           -> base, lex, syntax, resolve (单文件 FileHir + 13 TakeView + Stage-5 双 Hash)

Layer 2 — FCU 终态中端（零 nir::Package，对齐 docs/compilation/fcu-architecture/00..04）
  pool (luna_pool)             -> base             (8+24 SemanticPool + TypeRef{core,env} + TermView + InferenceArena)
  body_ir (luna_body_ir)       -> base, pool       (扁平 SoA BodyIr + 懒 TypeRefColumn + Witness 槽 + BodyIrBudget)
  fcu (luna_fcu)               -> base, hir, pool, body_ir (24 AnalUnit + Linear InFlightGuard + 96B FnVerificationSummary + .flimg v4)
  resolution (luna_resolution) -> base, pool, body_ir, fcu (唯一权威 TraitSolver + ImplOverlay + PtcSolver)
  comptime (luna_comptime)     -> base, pool, body_ir, fcu, resolution (64-bit ComptimeVal + ComptimeArena + 无指针 Slots + 32-bit Bc + 效应回调)
  elab (luna_elab)             -> base, hir, pool, body_ir, fcu, resolution, comptime (direct_passing + await_fact/BoundedStackPool + probe_candidate + Linear TrialTx)

Layer 3 — 验证、高阶 IIR 与严格隔离后端
  verify (luna_verify)         -> base, pool, body_ir, fcu, resolution (5 子验证器 + 私有局部 Tarjan SCC)
  iir (luna_iir)               -> base, pool, body_ir, fcu, resolution, verify (MonoKey/PhysicalKey + 82-Op IirUnit + 独立 IIR 优化 + CodegenBackend)
  backend_llvm (luna_backend_llvm) -> base, pool, iir, llvm_kit (全仓唯一依赖 llvm_kit 的薄适配层)

Layer 4 — 统一请求引擎与单二进制入口
  driver (luna_driver)         -> 全管线 + backend_llvm (统一 DriverEngine + 18 种请求 + 缓存/锁/链接)
  luna (bin)                   -> base, fmt, driver (CLI / fmt / serve rpc / packages-v1 / lsp / mcp)
```

## 快速验证命令

在仓库根目录执行（默认缓存不可写时传 `--cache-dir /tmp/luna-neo-cache`）：

```sh
./target/release/luna fmt --check compiler-neo
./target/release/luna check compiler-neo --workspace --sysroot library --cache-dir /tmp/luna-neo-cache
./target/release/luna test compiler-neo --workspace --sysroot library --cache-dir /tmp/luna-neo-cache
./target/release/luna build compiler-neo/luna --sysroot library --cache-dir /tmp/luna-neo-cache -o /tmp/luna-neo
/tmp/luna-neo --version
```

## 已知上游与 Stage-0 边界记录

- 冷缓存首次检查 `source_map` 依赖可能触发 [issues/0356-source-map-cold-cache-view-diagnostics.md](../issues/0356-source-map-cold-cache-view-diagnostics.md)（同缓存二次运行或先 build `compiler-neo/luna` 可绕过）。
- 当前 `packages/fast_num` 与 `packages/cli_kit` 在本机 Stage-0 基线上有既有检查失败，`driver` 与 `luna` 暂未在 `package.fl` 中挂接 `json_kit_neo` 与 `cli_kit`，待上游修复后再接入。
- `packages/llvm_kit` 当前覆盖 82/202 个 LLVM-C 符号，Phase 4 需在 `packages/llvm_kit` 增量补齐约 120 个 C-API 包装（严禁在 `compiler-neo/` 中绕过 `llvm_kit` 私写裸 `dlopen`）。

# 管线叠加属性（`attrs.pipeline`）

面向 Proposal 0013 原子 CGU 与 Typed Pass DAG 的声明式管线叠加属性，统一封装 `__flurry_pipeline_*` 官方保留键，按 `package -> module -> item` 确定性合并并参与 `CguAtomKey.augment_hash`：

- `with_rules(pkg)`：挂载后验超优化规则包（有序追加）。
- `with_pass(anchor, pass)`：在标准 Pass DAG 锚点注入自定义 Pass（有序追加）。
- `schedule(cursor_fn)`：挂载 `Exo 2` 风格用户态 Cursor 调度函数（有序追加）。
- `profile(mode)`：局部覆写优化档位（`.debug` / `.o1` / `.release_safe` / `.max_opt` / `.release_small`）。
- `joint_ra_sched(mode)`：选择后端 RA/调度求解档位（`.auto` / `.spl_dp` / `.bounded_unison` / `.ssa_chordal`）。
- `multiversion(targets)`：按 ISA 特性列表（如 `[.avx512, .avx2, .scalar]`）分叉并生成 CPUID 分发壳。
- `hydrate_group(group)`：指定 `HydrationGraph` `Merge` 分组。
- `section(name)` / `align_section(bytes)`：指定目标节区名与 2 的幂最小对齐（`<= 2^29`）。

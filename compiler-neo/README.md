# umbrala

纯 Flurry 自举编译器。当前由 Rust Stage-0 luna 构建。入口支持帮助和版本，
其余参数返回 2。尚不能编译 Flurry。独立的 [lex](lex/src/scanner.fl) 包已能按文件快照
扫描单词、标点、空白敏感算符、注释和含插值的字面量，尚未接入驱动。见 [语言契约](docs/research/language.md)、
[依赖选择](docs/research/packages.md) 和 [行为对照](docs/research/stage0.md)。

在仓库根目录执行，默认缓存不可写时给 check、test 和 build 追加
`--cache-dir /tmp/umb-cache`。

```sh
./target/release/luna fmt --check compiler-neo
./target/release/luna build compiler-neo/umbrala --sysroot library -o /tmp/umbrala
./target/release/luna check compiler-neo --workspace --sysroot library
./target/release/luna test compiler-neo --workspace --sysroot library
/tmp/umbrala --version
```

空缓存单独 check 或 test 可能在 source_map 触发 [Stage-0 E7302](../issues/0356-source-map-cold-cache-view-diagnostics.md)。
上面的顺序先构建 CLI，再用同一缓存检查工作区。

## 目标依赖图

箭头指向依赖。只在有可测试实现时把包加入 umbrella。

```text
umbrala → driver → syntax → lex → source_map
                 → resolve → syntax
                 → elab → resolution → pool
                        → comptime → body_ir → pool
                        → resolve
                 → verify → body_ir
                 → iir → verify
                 → backend_llvm → iir
                                → llvm_kit
```

driver 负责包图、锁、请求上下文和失效。只读源码快照经 token、AST、模块树、
HIR 到单飞 FCU 查询。用 arena_kit 和 intern_kit 驻留节点，按声明头和正文分别记录依赖。
pool 保存共享 core，引用端附带 substitution。BodyIr 保留高层结构和阶段信息。
所有 IR 通过携带上下文的 Display 输出稳定、可转义的 S-expression。

## Elaboration 接口草图

- target() 通过 direct_passing 提供只读目标。observe(key) 命中就直接返回；
  缺失时 wait(key, version) 交出一次 continuation。region 登记后再核对版本，
  防止登记期间丢失唤醒。恢复时重读前提，无进展时报告环或未解约束。
- probe(candidate) 安装 emit、spend 和 request_comptime handler。隔离诊断与
  rollback_kit 日志，阻止不可重放操作。候选失败撤销，唯一胜者提交。
  嵌套求值通过请求回到 elab，保持 comptime 包无反向依赖。
- resolution 接收阶段、局部 impl 环境和类型义务，交付稳定 witness。
  verify 与 iir 沿用同一选择。冻结前消除活动推断洞、waiter 和 continuation，
  保留合法运行时依赖。只将稳定结果与依赖指纹写入 .flimg。

## 产物边界

verify 给出资源、可达性与清理计划。backend_llvm 只接收已验证且单态化的 IIR
及目标配置，返回对象、位码或诊断。LLVM 句柄在适配层释放。驱动负责链接与运行。
自举验收需先对照 luna 的诊断和 O0/O2 行为，再由 Stage-1 重建 Stage-2 并检验等价性。

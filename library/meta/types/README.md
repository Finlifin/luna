# 类型查询

本模块提供编译期 `Object` 集中绑定与 `Type` 的 `ComptimeEq` 协议实现。
类型关系、标量/结构/记录/限定/大小谓词由编译器 `Type.predicates.*` 与 `Type.vars.{Closure, EffectRow, ErrorRow, ReachSet, Any}` 承载，并严格保留 `Unknown` 与 `IllFormed` 分级（绝不将未决命题解释为 `false`）。程序状态、堆内存有效性、指针别名与资源计数属于程序验证层，不属于类型 PTC。

# 代码生成约束属性（`attrs.codegen`）

- `max_frame(bytes: usize)`：产生 `{ __flurry_codegen_max_frame: bytes }`，为函数或模块声明 Push 模式栈帧硬上限，由后端寄存器分配器、帧布局器与单调 `CertifiedBound` 契约共同核验（子项不可放宽父模块上限）。
- `naked`：产生 `{ __flurry_naked: true }`，标记零编译器生成序言/尾声的裸入口函数（要求 `unsafe fn`，用于 `flurry_rt._start` 等底层入口）。

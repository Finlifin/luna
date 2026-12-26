# Inline effect 展开后仍保留原接收者的运行时依赖环境

在 `inline fn` 里构造 `Item<self>`，读取其归属对象的字段并用
`inline effect` 发送普通整数。没有从函数向外传递指针或句柄。

## 复现

在工作树根目录，基线 `40c9ffff`，固定 Stage-0 SHA-256 为
`a584a542b0157bb78f8f4dd9107b58fbf7622795afe25d43522c84ae81602bf2`。

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 \
    --luna-bin target/grand-challenge/stage0 -- \
    test issues/gc-blossom-inline-owner/repro.fl --sysroot library --cache-dir tmp/blossom/cache
```

测试编译退出码为 1。LLVM-C emission 前的 IIR 验证失败，包含
`dangling-runtime-env`、`local[5]` 和
`local(owner=21357, slot=0) has no in-scope local or delivery entry`。
声明编号随工程变化。

## 对照与预期

只去掉 `visit` 和 `emit` 的两个 `inline` 修饰，原断言通过。内联时
`Item<self>` 的依赖环境也应投影到调用方接收者，发送 3 + 2 得到 5。
需检查内联复制后局部值和指令类型引用的环境替换，保留现有悬空环境校验。

## 第二种触发路径

同一命令把输入路径换成 `lift.fl` 也会以 1 退出，报告
`local(owner=21356, slot=1)`。这次 `inline fn` 没有构造局部句柄，
接收者类型自身带有 `quote context: lift *Context`。
它只在向内联效应交付参数时调用普通的 `self.load()`。

ALG-004 的单点配对查询使用图所属的四字节顶点视图。流式输出单独借用
`SoaVec` 的配对列，通过 `inline effect` 发出端点，避免将整个图及其分配器
依赖带入输出路径。这一分工保留了归属检查和零拷贝输出，不能据此认定
以上两类内联依赖环境都已获得支持。

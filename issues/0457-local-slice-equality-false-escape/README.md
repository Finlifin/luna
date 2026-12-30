# 0457 局部 Vec 切片与输入切片比较误报借用逃逸

ALG-081 验证解码结果时，`out.as_slice() == source` 仅比较内容并返回 bool。
两个操作数的元素类型均为 u8，本例没有可持久化地址的元素。
[复现](repro.fl) 在第六行报告 E7306，诊断认为 eq 将局部 out 的借用写入了参数 source。
[对照](control.fl) 使用长度与唯一字节比较，运行成功。
应保留比较调用的一般效果检查，查明切片相等实现的内存效果摘要。

在工作树根目录使用 x86-64 Stage-0 执行

```sh
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin target/grand-challenge/stage0 -- check issues/0457-local-slice-equality-false-escape/repro.fl --sysroot library --cache-dir target/grand-challenge/ml-cache
python3 -B development/luna_safe.py --max-jobs 1 --timeout 120 --luna-bin target/grand-challenge/stage0 -- run issues/0457-local-slice-equality-false-escape/control.fl --sysroot library --cache-dir target/grand-challenge/ml-cache
```

第一个命令退出 1，第二个退出 0。

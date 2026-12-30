# 0470 同名生成结构体作为泛型实参时出现链接符号冲突

状态为待处理。请检查生成类型的声明身份、泛型实例去重和符号编码。
复现版本 `65d5415d`，Linux x86-64，Stage-0 与
[Web 复现](../0471-cached-web-tests-crash-in-async-slot-initialization/README.md) 相同。

[Schema](../../packages/sql_kit/src/schema.fl) 当前给不同表集合生成不同的类型名。
以下实验只将两个生成器的名字各自固定，保留表字段、执行器和全部消费端测试。

```bash
S0=/home/fin/luna/target/cargo/release/luna
scratch=$(mktemp -d)
src="$PWD/packages/sql_kit/src/schema.fl"
sed '8s/meta.str_to_symbol(name)/.SqlCatalog/;40s/meta.str_to_symbol(name)/.SqlSchema/' \
  "$src" >"$scratch/schema.fl"
python3 -B development/luna_safe.py --quiet-summary --max-jobs 1 --timeout 110 \
  --luna-bin "$S0" -- test tests/sql_kit --sysroot library --overlay "$src=$scratch/schema.fl"
```

实际退出 1，诊断为 `conflicting definitions of linkage symbol`，冲突实例为
`Session.bind_tables`，符号中含 `sql_consumerN9_SqlSchemaG0`，两侧均显示
`DeclId(21838)`。去掉 overlay 后退出 0，5 项消费端测试通过。

预期不同结构体身份可以参与不同泛型实例的符号编码，生成器不必向展示名称拼入字段类型 ID。
如果同名生成本身有冲突，应在构造类型时定位到源码并解释冲突。

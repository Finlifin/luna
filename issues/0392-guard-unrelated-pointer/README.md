# 0392 · 受写锁保护的聚合类型含未访问的指针列

Linux x86-64，Stage-0 `91b75a1ff`。检查在写凭证析构时报 E7302。
只把未访问的 `other: Vec<*u32>` 改成 `other: Vec<u32>`，诊断消失。
两种写法在冷缓存、热缓存和禁用缓存下分别稳定失败和通过。

`append` 仅扩容 `items`，没有读写 `other` 或通过它的元素访问任何对象。
这两个用例都应通过。不能从类型中含有指针推断锁的位置属于被释放的
向量缓冲区。实际场景见 `compiler-neo/fcu/src/decl_table.fl` 的写锁。

```sh
case_dir=$(mktemp -d)
src=issues/0392-guard-unrelated-pointer/repro.fl
sed 's/other: Vec<\*u32>/other: Vec<u32>/' "$src" > "$case_dir/value.fl"
for file in "$src" "$case_dir/value.fl"; do
    cache=$(mktemp -d)
    for run in 1 2; do
        timeout 60 ./target/release/luna check "$file" --sysroot library --cache-dir "$cache" -j 1
    done
    timeout 60 ./target/release/luna check "$file" --sysroot library --no-cache -j 1
done
```

# 0363 Stage-0 把清单对象里的展开解析为 RangeTo

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `8df016d2`

在 `dev` 的 `5de2d0341` 上，从仓库根目录运行以下命令。三个输入只改变对象字段，使用相同的包入口。

```sh
set -u
scratch=$(mktemp -d)
dir="$scratch/pkg"
mkdir "$dir"
for fields in '...BASE, name: "app"' 'name: "app", ...BASE' 'name: "app", name: "other"'; do
    printf 'const BASE = { name: "base" }\npub const PACKAGE = { %s, entry: "lib.fl" }\n' "$fields" > "$dir/package.fl"
    printf 'pub const value = 1;\n' > "$dir/lib.fl"
    cp "$dir/package.fl" "$scratch/input.fl"
    timeout 30 ./target/release/luna dump "$scratch/input.fl" --emit ast --sysroot library --cache-dir /tmp/luna-neo-wave1
    timeout 30 ./target/release/luna metadata "$dir" --format text
    echo "exit $?"
done
```

## 实际行为

两种包含 `...BASE` 的顺序都生成 `(RangeTo (Symbol .BASE))`。
`metadata` 均退出 1，报告 `unsupported entry (Some(RangeTo)) inside manifest object literal`。
第三组输入退出 1，报告 `duplicate key 'name' in manifest object literal`，符合预期。

## 清单契约与实现边界

按 Wave 1 验收确定的清单契约，前两组都应解析出包名 `app`。显式字段优先于展开引入的默认值，
再次显式声明同一字段仍应报错。对应的自举回归是
[`explicit_manifest_fields_override_spread_defaults`](../compiler-neo/resolve/src/tests.fl)。

- [对象解析](../compiler/parse/src/expressions.rs#L913) 只尝试属性和表达式，
  无法将这里的 `...BASE` 交给清单求值器已有的 `ExpandArg` 分支。
- [清单求值](../compiler/pkg_manifest/src/manifest.rs#L1525) 另有顺序问题。
  静态检查可见显式属性用 `map.insert` 判重，展开用 `map.extend` 直接覆盖。
  只修解析仍会让第一组误报重复，第二组得到 `base`。这两种结果是对代码路径的分析，
  当前二进制在进入该分支前已拒绝输入。

[现行文法](../docs/grammar/syntax#L84) 的普通对象产生式只列出 `property | expr`，
[扩展调用](../docs/grammar/syntax#L172) 才显式列出 `extend_arg`。
本例记录清单语境，不据此给一般对象表达式补定覆盖语义。

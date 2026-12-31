# Stage-1 对经方法返回的子对象与同级字段丢失分离证明

## 复现

在 Luna 仓库根目录复现。源码基线为 `cc8fbad29`，编译器来自 `f633c94ee` 的自举，在 Linux x86-64 上运行。下文用 `S1=target/bootstrap-28df3b8bc/stage1`，其他检出可换成对应的 Stage-1。

在 `target/copper/borrow/` 下新建以下两个文件。

`package.fl`

```flurry
pub const PACKAGE = {
    namespace: "lang.flurry.tests",
    name: "probe_borrow",
    version: "0.1.0",
    entry: "main.fl",
    implicit_prelude: false,
    dependencies: {
        std: { namespace: "lang.flurry" },
        lava_windows: { namespace: "lang.flurry.demos", version: "^0.1.0", path: "../../../demos/copper/lava_windows" },
        lava_edit: { namespace: "lang.flurry.demos", version: "^0.1.0", path: "../../../demos/copper/lava_edit" },
        copper_input: { namespace: "lang.flurry.packages", version: "^0.1.0", path: "../../../packages/copper_input" },
    },
}
```

`main.fl`

```flurry
use lava_windows.Workspace;
use lava_edit.RegisterBank;
use copper_input.Event;

struct App {
    ws: Workspace,
    bank: RegisterBank,
}

fn input(a: *App, e: Event) {
    let _ = a.ws.active().editing.handle_shared(e, a.bank);
}

pub fn main() -> i32 {
    var app = App { ws: Workspace.new(), bank: RegisterBank.new() }
    input(app.ref, Event { key: .escape });
    0i32
}
```

```bash
"$S1" build target/copper/borrow --sysroot library -j 4 -Z backend=tpde -O 0 -o target/copper/borrow/bin
```

## 实测与对照

编译退出 1。第 11 行 `a.bank` 报 `E7307 cannot prove the required storage relationship`。[Workspace.active](../demos/copper/lava_windows/src/workspace.fl) 返回 `&self.buffers.buffer() *Buffer`，而 [Editing.handle_shared](../demos/copper/lava_edit/src/dispatch.fl) 要求 `separated(shared, self)`。

把上面的 `input` 换成下面两个函数，构建和运行均退出 0。该对照仍在调用点证明 `a.ws` 和 `a.bank` 分离。

```flurry
fn edit(ws: *Workspace, e: Event, bank: *RegisterBank)
where
    requires separated(ws, bank),
{
    let _ = ws.active().editing.handle_shared(e, bank);
}

fn input(a: *App, e: Event) {
    edit(a.ws, e, a.bank);
}
```

## 预期与验收

核查同一根对象的互异字段在方法返回可达视图、容器借用、字段投影后，能否从现有契约推出分离。如果信息充分，直接调用和上述拆分应一致。如果还需要额外契约，诊断应指出丢失的证明及需要补充的视图信息。

加入对照拒绝用例，覆盖同一字段、可能重叠的返回借用、受重分配影响的失效视图。不要把任意两条不同的投影路径直接当成分离。

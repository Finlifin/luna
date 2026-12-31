# Flurry 应用语料

[Copper 版 Lava](copper/README.md) 是独立构建的交互式终端编辑器。运行 `demos/copper/build.sh` 后启动 `target/copper/lava`，也可以使用无头按键回放。

五个独立的 Flurry 命令行程序共享一份工作区锁文件。每个程序直接读取外部文件，运行完整的应用流程，把结果写入调用者指定的位置。可以单独取用，也可以固定输入快照，比较不同编译器生成的可执行文件。

| 程序 | 输入与输出 | 主要工作 |
| --- | --- | --- |
| [freight](freight/src/main.fl) | 城市地图 → 分时库存账本 | 反向寻路、车辆调度、道路竞争、生产与消费 |
| [rollup](rollup/src/main.fl) | 两张 CSV 表和查询 → 排名报表 | 列绑定、筛选、哈希连接、分组、排序和 CSV 转义 |
| [relief](relief/src/main.fl) | OBJ 模型 → PPM | 多边形三角化、双视角光栅化、深度测试、阴影过滤和着色 |
| [folio](folio/src/main.fl) | Markdown → 逐屏 PPM 和帧索引 | Silver 文档排版、字形缓存、可见区裁剪和离屏渲染 |
| [catalog](catalog/src/main.fl) | Flurry 源文件清单 → 声明索引和文件统计 | 自举编译器词法、语法、单文件解析并降到 HIR |

## 构建和快速检查

从仓库根目录执行。LUNA 默认指向本仓库的 Stage‑0。在独立 worktree 中可先把 LUNA 环境变量设为已有 Stage‑0 的绝对路径。BIN 和 DATA 都放在源码目录外，换一份产物时选另一个 BIN。Python 仅用于生成输入、启动子进程和独立校验。

~~~bash
set -eu
LUNA=${LUNA:-target/release/luna}
WORK=$(mktemp -d)
BIN="$WORK/bin3"
DATA="$WORK/small"
mkdir -p "$BIN"
"$LUNA" lock demos --check
"$LUNA" check demos --workspace --locked --sysroot library --cache-dir "$WORK/cache" -j 4
for name in catalog folio freight relief rollup; do
    timeout 240 "$LUNA" build demos -p "$name" --locked --opt-level 3 \
        --sysroot library --cache-dir "$WORK/cache" -j 4 -o "$BIN/$name"
done
python3 -B demos/test_apps.py "$BIN"
python3 -B demos/corpus.py prepare "$DATA" --size small --seed 42
python3 -B demos/corpus.py run "$DATA" "$WORK/out3" --bin "$BIN"
python3 -B demos/corpus.py verify "$DATA" "$WORK/out3"
~~~

修改包源码后用 `luna lock demos` 重算工作区锁。涉及 packages 下的依赖包时还要更新对应工作区的锁。

## 直接使用

下列示例沿用上面的环境变量。每个应用成功时退出 0，参数不合法时退出 2，输入、处理或写入失败时返回其他非零值。请先创建输出目录。

~~~bash
"$BIN/freight" demos/freight/district.map 300 32 "$WORK/ledger.csv"
"$BIN/rollup" demos/rollup/example/{orders.csv,tags.csv,report.query} "$WORK/report.csv"
"$BIN/relief" demos/relief/pavilion.obj "$WORK/pavilion.ppm" 800 600 -0.6 0.55
"$BIN/folio" packages/README.md "$WORK/manual" 960 640 dark
find compiler-neo/lex/src -name '*.fl' | LC_ALL=C sort > "$WORK/list.txt"
"$BIN/catalog" "$WORK/list.txt" "$WORK/lex"
~~~

### Freight

参数依次为地图、步数、每仓每步产量、账本。步数和产量都在 1 到 1,000,000 之间。地图是等宽的 ASCII 文本，每行一条街区带。

| 字符 | 含义 |
| --- | --- |
| # | 不通行 |
| . | 普通道路，每步允许一辆车进入 |
| = | 主干道，每步允许四辆车进入 |
| D | 仓库，每步允许两辆车进入 |
| 1–9 | 商店，每步需求量等于该数字，允许一辆车进入 |

每店一辆车，每车装载 128 单位。选择仓库时估算往返距离、现有库存和待装订单的生产等待时间。地图双向通行，车辆沿原路返回，每步轮换车辆更新顺序。未满足的需求计入损失。账本逐步核对产量、库存、在途量和消费量。每个仓库保存一张全图距离场，仓库数和地图面积共同决定内存占用。

### Rollup

参数依次为左表、右表、查询文件和输出 CSV。两表都含表头。查询使用空白分词，列名区分大小写，列名中不能包含空白。以下是 [示例查询](rollup/example/report.query) 的语法。

~~~text
join <左键> <右键>
[where <左表列> <比较符> <整数>] ...
group by <右表列>
sum <左表列>
order by <sum|count> <asc|desc>
~~~

支持 =、<、<=、>、>=。筛选条件取交集。键按文本做内连接，重复匹配全部保留。数值按有符号 128 位整数解析，溢出报错。输出列为 key、count、sum，排名相同的组按键升序排列。这个程序提供内存分析查询，尚无事务、持久存储或完整 SQL 解析。

### Relief

参数依次为 OBJ 文件、PPM 文件、宽、高、偏航角和俯仰角。宽高范围为 16 到 4096，角度用弧度。支持 v 和 f 记录、正负位置索引和凸多边形扇形剖分，忽略材质、纹理和顶点法线。相机按模型包围球自动取景。使用正交投影、双面几何法线、定向光和 3×3 阴影过滤。

### Folio

参数依次为 Markdown 文件、输出前缀、宽、高和 light 或 dark。宽高范围为 128 到 4096。输出前缀加上 -0.ppm、-1.ppm 等后缀表示连续视口，.csv 记录实际滚动位置和绘制统计。末屏对齐底部，可能与上一屏重叠。离屏路径使用 Silver 的 CPU 参考渲染。私有字形图集满时重新测量当前文本或重建当前帧，单次测量或单帧仍须能装入空图集。

### Catalog

参数为 UTF-8 文件清单和输出前缀。每行一个路径，相对路径按进程工作目录解释。多个文件共享符号池。-symbols.csv 记录声明和字节范围，-files.csv 记录各阶段诊断数和节点数。逐文件建立索引时允许缺少外部导入和语法恢复，诊断数是输出的一部分。这里没有执行跨包类型检查和后端代码生成。

## 准备与复用输入

~~~bash
python3 -B demos/corpus.py prepare "$WORK/standard" --size standard --seed 783
python3 -B demos/corpus.py prepare "$WORK/large" --size large --seed 20261220
python3 -B demos/corpus.py run "$WORK/large" "$WORK/land" --bin "$BIN" --only relief
python3 -B demos/corpus.py verify "$WORK/large" "$WORK/land" --only relief
~~~

| 规模 | 订单 | 城区和步数 | 地形三角形 | 正方形图像边长 | 源文件范围 |
| --- | ---: | --- | ---: | ---: | --- |
| small | 12,000 | 48² × 300 | 8,192 | 512 | 编译器前端四包、ecs_path、csv_kit |
| standard | 300,000 | 160² × 1,500 | 204,800 | 1,280 | compiler-neo 各包 |
| large | 1,500,000 | 320² × 4,000 | 1,179,648 | 2,048 | compiler-neo 和 packages 各包 |

准备步骤需要一个新目录。它复制仓库源文件和手册，生成带热点商品、退款、重复标签、缺失键和多行字段的关系数据，构造街区和多频率地形。每份输入都能独立保留。实际业务数据也可直接交给相应程序。校验脚本只对配套生成器定义的输入和查询负责。

校验通过 SQLite 独立计算连接与排名，按地图核对产量和总需求，检查图像结构、着色覆盖、翻页和声明范围。图像与索引的结构检查无法证明逐像素、逐声明等价。比较编译器时把 OTHER_BIN 设为另一套可执行文件所在目录，固定同一份 DATA，分别写入空输出目录，再用下列命令核对全部文件。

~~~bash
python3 -B demos/corpus.py run "$DATA" "$WORK/candidate" --bin "$OTHER_BIN"
python3 -B demos/corpus.py verify "$DATA" "$WORK/candidate"
diff -qr "$WORK/out3" "$WORK/candidate"
~~~

测量时直接启动各应用，单独记录每个进程。生成数据、构建、Python 校验和文件比对放在计时区外。应用本身包含文件读写，特别是逐屏 PPM 导出可能受存储速度影响。固定机器、目标指令集、浮点设置、字体环境和缓存条件，保留各项结果以及所有诊断差异。若图像不同，应检查变化来源后再解释性能结果。

## Silver GUI 桌面示例

独立于上述五个命令行语料应用，[silver/](silver/) 目录收录了基于 Silver GUI 技术栈的桌面演示程序与基准套件（包括 `atelier`、`calculator`、`csv_editor`、`gallery`、`markdown_viewer`、`player`、`silver_bench`、`studio`、`svg_viewer` 及共享模块 `shared/`）。每个子目录自带 `package.fl`、`README.md` 与 `run.sh` 构建运行脚本，可从仓库根目录直接执行（例如 `demos/silver/calculator/run.sh`）。

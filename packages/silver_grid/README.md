# silver_grid

面向 Silver 编辑器和终端的固定网格 GPU 表面。Linux 复用 silver_window 的 Wayland 窗口、输入与剪贴板，使用 EGL。Windows 使用 Win32 和 WGL。两端优先使用硬件 OpenGL 4.3。初始化失败时自动使用 CPU，共用轮廓、字形缓存和实例数据，按相同的八重纵向采样规则计算覆盖率。Windows 使用 GDI DIB，Linux 使用 Wayland 共享内存。可设置 SILVER_GRID_BACKEND=cpu 或 gpu 强制后端，用 Surface.is_gpu() 检查实际选择。当前约定一个 UI 线程拥有一个活动 Surface。

每格 20 字节，输入为标量、前景和背景 RGB、样式位、组合标记。EditorView 只访问视口内的行，TerminalView 按终端模式映射颜色和光标。按顺序调用 Surface.open、poll、resize、paint 和 present，坐标通过 Surface.at 从物理像素转成网格。wait 可以阻塞等待窗口事件。正常绘制不读回像素。

Linux 用 Fontconfig 和 FreeType 提取字形轮廓，Windows 用 GetGlyphOutlineW。CPU 整理几何和实例，计算着色器在 GPU 上积分覆盖率并写入 R8 图集，顶点和片段着色器以一次实例化绘制合成背景、字形、样式与光标。仅上传发生变化的实例区间。图集同时保留 4095 个非空字形，窗口缩放时重建。Windows 当前只查询单个系统等宽字体，超出 BMP 的字符使用替代字形。两端不提供彩色 Emoji 或复杂文字塑形。

在仓库根执行 `packages/silver_grid/native/build.sh /绝对路径/程序目录 [windows]`。需要 glslangValidator，Linux 需要 Silver Wayland 构建依赖、OpenGL、EGL、wayland-egl、fontconfig 和 freetype2。Windows 交叉编译需要 Zig、Python 以及本机 Khronos GL/KHR 头文件。共享库随可执行文件放置。见 `demos/silver/studio` 的 GPU 读回用例。

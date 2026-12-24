# Reel 引擎架构

[English](engine-architecture.md) · [文档首页](README.zh.md) · [Aside 语言规范](aside-language.zh.md) · [创作指南](https://reelvn.com/zh/docs/quickstart)

本文记录 Reel 的跨模块边界、所有权规则与核心架构不变量。面向作者的接口参数与默认值直接写在 Rust 声明旁的英文 `///` 注释中。

## 1. 创作模型

Reel 让创作者用同一种语言（`Aside`）自由表达视觉小说、自定义 UI、实时着色器特效、Meta-VN 玩法（假桌面操作系统、UI 故障失真、跨回退记忆）以及嵌入的 2D 游戏。

- **统一舞台与生命周期**：普通函数组织流程，舞台节点组成画面，活动表达随时间的变化，`scope` 与 `reading` 统一管理临时节点、任务与对白状态。
- **自由组合**：对白、选项、菜单、自定义着色器、音频与 2D 玩法可在任意函数中自然穿插。

## 2. 模块边界

| 层级 | Crate | 职责 |
| --- | --- | --- |
| **语言与虚拟机** | `aside-syntax`, `aside-compiler`, `aside-vm`, `aside-host`, `aside-host-macros`, `aside-std`, `aside-lsp` | 无损语法树、编译器、嵌入式字节码 VM、宿主 ABI、标准库与 LSP。完全独立于窗口、GPU 与媒体。 |
| **基础与打包** | `reel-core`, `reel-package`, `reel-storage` | 公共标识、粗粒度物理内存预算、资产读取接口、ASB/RTP/RPK 归档与原子存盘。 |
| **引擎层** | `reel-engine` | 会话、舞台/UI 脚本接口、对白/历史、活动动画、作用域、响应式绑定，以及事件溯源式剧情存读档与回退。 |
| **UI、排版与渲染** | `reel-ui`, `reel-text`, `reel-render` | 舞台树、Taffy 布局、控件、Parley/HarfRust 文字整形与编辑、WGPU（桌面/Android/Web）与 GXM（PS Vita）渲染。 |
| **音频与媒体** | `reel-audio`, `reel-media` | 无锁实时混音（基于 Kira）、CPAL / Vita `AudioOut`、软件解码与 Vita 硬件（`AvPlayer` NV12）视频解码。 |
| **播放器与工具** | `reel-player`, `reel-cli`, `reel-editor`, `reel-web`, `reel-android`, `reel-dev` | 平台适配、主循环、资源加载、打包导出 CLI、WebGPU 与 Android 入口，以及基准与校验工具。 |

- 所有生产 crate 均启用 `#![forbid(unsafe_code)]`；原生平台句柄隔离在平台适配层（`wgpu`、`vita-native`、`cpal`、Web/Android 绑定）。
- 借用的上游基底（`reel-ui` 源自 Masonry、`reel-text` 源自 Parley、`reel-audio` 源自 Kira、`aside-syntax` 源自 Rowan）保留在独立 crate 中并维护原始许可证与出处说明。

## 3. 运行时架构

播放器清晰划分为三层：

1. **Platform**：系统事件循环、窗口/表面生命周期、文件系统/APK/HTTP 资产读取与原子存储。
2. **Player**：GPU 渲染后端（`reel-render`）、已解码资源与图片缓存、音视频后端，以及基于已呈现帧的输入路由。
3. **Session**：脚本 VM、舞台树、活动动画、对白/阅读状态，以及剧情存读档与回退运行器。

- **主循环**：由输入、活动动画/时钟、后台 I/O 完成事件和 GC 驱动。静止画面复用上一帧已接受输出；`game.configure(frame_rate: ...)` 设定连续动画帧率。
- **已呈现帧输入**：命中测试、焦点、指针捕获与模态范围始终对齐最近接受的帧。`GamepadConfirm` / `GamepadBack` 在 Vita 上对应圆圈/叉，其余平台对应 South/East。

## 4. 内存预算与所有权

- **仅约束粗粒度物理内存域**：`BudgetPool` 与 `BudgetGroup` 仅用于约束大块物理资源——VM 堆上限、GPU 纹理与渲染目标、CPU 已解码图片、音视频缓冲及挂载归档索引。小型内部 `Vec`、每帧临时栈、网格和元数据不做逐次扩容的互斥锁微记账。
- **桌面默认上限**：GPU 资源 1 GiB、离屏目标 1 GiB、CPU 已解码资源 512 MiB。
- **PS Vita**：依据内核实测 MAIN/CDRAM 空闲量与连续视频内存分配额度；`[vita].script_memory_mib` 设定启动 VM 堆上限。
- **显式生命周期**：移除节点或关闭 `scope` 时自动取消其拥有的任务、活动与媒体。实时音频回调严禁分配内存、执行 I/O 或等待主线程。

## 5. 舞台、布局、文字与渲染

- **舞台与响应式**：每个节点至多有一个父节点。`bind` 与 `derive` 驱动响应式属性；舞台同步按脏字段增量更新，避免为单个属性变化重解析整张属性表。布局支持固定 `stack` 与 Taffy 弹性/网格布局。
- **文字**：`reel-text` 负责字体回退、整形、竖排、富文本、注音、仅重绘的逐字显现 `reveal`、整段缩放适配与 IME 编辑。
- **渲染**：UI 录制紧凑绘制命令，在 WGPU（桌面/Android/Web）与 GXM（PS Vita）上以线性预乘色彩空间合成并输出 sRGB。纯 Aside `effect`/`mask` 着色器编译为 WGSL 或 Vita 离线 GXP（`psp2cgc`）。
- **纹理与视频**：支持 `BC1`/`BC3`、`P8`、`RGBA8`/`RGBA16F`、`REELATL2` 图集、分块 mip 金字塔，以及 GPU 采样的平面 YUV420 / NV12 视频（支持 `top_bottom` 透明通道）。Vita 硬件 `AvPlayer` 限制同时仅允许 1 路活跃硬件解码器。

## 6. 资产、媒体与打包

- **资源查找顺序**（区分大小写）：桌面依次查找 `resources/@<target>/` → `resources/@desktop/` → `resources/`；Vita 等目标依次查找 `resources/@<target>/` → `resources/`。
- **分发格式**：字节码打包为 `game.asb`，外置 UTF-8 文本池与翻译目录打包为 `game.rtp`，资源打包为 `resources*.rpk`（Web 端配合 `game.web.json` 按字节范围按需读取）。
- **音视频**：原生音频对大音轨流式播放、短音效常驻内存。视频时钟在 0.25×–4× 变速下跟随实际 PCM 消耗（无声视频跟随会话时间）。

## 7. 剧情存档、历史跳转与回退

Reel 保持 VM 内核纯净，不把存档或回退逻辑耦合进虚拟机：

- **剧情存档**：保存可序列化的剧情状态、章节位置/锚点、已记录的选项与小游戏结果（`story.record`）、对白历史与缩略图——不包含字节码偏移或原生句柄，跨脚本修改与引擎升级保持稳定。
- **回退与历史跳转**：在快进定位模式下重新进入当前章节（自动跳过瞬态动画/等待/音效并重放已记录决策），到达目标点后**原地 Diff 和解舞台与音频**——未变的背景、立绘与 BGM 保持无缝衔接，无需重启 VM。
- **持久 Meta 状态**：`persistent` 独立于剧情存档槽位且不受回退影响，天然支持全局解锁、设置以及“记住玩家曾回退或读档”的 Meta-VN 演出。

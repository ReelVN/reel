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
| **基础与打包** | `reel-core`, `reel-package`, `reel-storage` | 公共标识、资源预算、资产读取、ASB/RTP/RPK 格式与原子存储。 |
| **引擎层** | `reel-engine` | 会话、舞台与 UI 脚本接口、对白历史、活动、作用域、响应式绑定，以及检查点捕获与恢复。 |
| **UI、排版与渲染** | `reel-ui`, `reel-text`, `reel-render` | 舞台树、Taffy 布局、控件、Parley/HarfRust 文字整形与编辑、WGPU（桌面/Android/Web）与 GXM（PS Vita）渲染。 |
| **音频与媒体** | `reel-audio`, `reel-media` | 无锁实时混音（基于 Kira）、CPAL / Vita `AudioOut`、软件解码与 Vita 硬件（`AvPlayer` NV12）视频解码。 |
| **播放器与工具** | `reel-player`, `reel-cli`, `reel-editor`, `reel-web`, `reel-android`, `reel-dev` | 平台适配、主循环、资源加载、打包导出 CLI、WebGPU 与 Android 入口，以及基准与校验工具。 |

- 编译器产物和发行包使用 B02，加载器仅接收此格式。执行、源码位置和异常处理共用指令边界。内联缓存属于正在执行的 VM，接收者布局变化、结构编辑和恢复 VM 后都不得复用失效的查找结果。
- 平台适配层持有原生句柄。`aside-vm` 和 `reel-ui` 当前均禁止使用不安全 Rust。
- 借用的上游基底（`reel-ui` 源自 Masonry、`reel-text` 源自 Parley、`reel-audio` 源自 Kira、`aside-syntax` 源自 Rowan）保留在独立 crate 中并维护原始许可证与出处说明。

## 3. 运行时架构

当前由 `StoryRuntime` 驱动 `AsideSessionUi`，再由后者协调引擎的 `SessionVm`。目标是把每项职责明确归给以下三层之一。

1. **Platform** 负责事件循环、窗口表面生命周期、资产读取和原子存储。
2. **Player** 负责渲染、解码资源、媒体后端与基于已接受帧的输入路由。
3. **Session** 负责脚本状态、舞台、活动、对白和剧情进度。

- **主循环**：由输入、活动动画/时钟、后台 I/O 完成事件和 GC 驱动。静止画面复用上一帧已接受输出；`game.configure(frame_rate: ...)` 设定连续动画帧率。
- **已呈现帧输入**：命中测试、焦点、指针捕获与模态范围始终对齐最近接受的帧。`GamepadConfirm` / `GamepadBack` 在 Vita 上对应圆圈/叉，其余平台对应 South/East。

## 4. 内存预算与所有权

- **资源记账**　`BudgetPool` 和 `BudgetGroup` 目前通过共享账户与票据计费。除大型资源外，还覆盖临时空间、元数据、快照和完成队列。目标是只约束 VM 堆、纹理、渲染目标、已解码资源、媒体缓冲和挂载归档索引等大块物理内存。
- **桌面默认上限**：GPU 资源 1 GiB、离屏目标 1 GiB、CPU 已解码资源 512 MiB。
- **PS Vita**：依据内核实测 MAIN/CDRAM 空闲量与连续视频内存分配额度；`[vita].script_memory_mib` 设定启动 VM 堆上限。
- **显式生命周期**：移除节点或关闭 `scope` 时自动取消其拥有的任务、活动与媒体。实时音频回调严禁分配内存、执行 I/O 或等待主线程。

## 5. 舞台、布局、文字与渲染

- **舞台与响应式**　节点至多有一个父节点。`bind` 和 `derive` 驱动属性更新。同步和可暂停的批量写入使用同一张属性图，所有候选值和绑定共同通过校验后才一起发布。宿主将暂停的批次保留为 GC 根，直至完成或取消。已经失效的批次无法继续执行。派发刷新任务后，无论回调是否开始，派生结果是否有效都由堆统一判定。部分更新仍会读取整张属性表，按字段增量同步舞台是 v2 目标。布局支持固定堆叠及 Taffy 弹性和网格布局。
- **文字**：`reel-text` 负责字体回退、整形、竖排、富文本、注音、仅重绘的逐字显现 `reveal`、整段缩放适配与 IME 编辑。
- **渲染**　桌面、Android 和 Web 由 WGPU 执行 UI 命令，PS Vita 使用 GXM。两个后端均使用线性预乘色彩并输出 sRGB。紧凑帧命令格式是 v2 目标。Aside 的 `effect`、`mask` 着色器编译为 WGSL 或离线生成的 Vita GXP。
- **纹理与视频**：支持 `BC1`/`BC3`、`P8`、`RGBA8`/`RGBA16F`、`REELATL2` 图集、分块 mip 金字塔，以及 GPU 采样的平面 YUV420 / NV12 视频（支持 `top_bottom` 透明通道）。Vita 硬件 `AvPlayer` 限制同时仅允许 1 路活跃硬件解码器。

## 6. 资产、媒体与打包

- **资源查找顺序**（区分大小写）：桌面依次查找 `resources/@<target>/` → `resources/@desktop/` → `resources/`；Vita 等目标依次查找 `resources/@<target>/` → `resources/`。
- **分发格式**：字节码打包为 `game.asb`，外置 UTF-8 文本池与翻译目录打包为 `game.rtp`，资源打包为 `resources*.rpk`（Web 端配合 `game.web.json` 按字节范围按需读取）。
- **音视频**：原生音频对大音轨流式播放、短音效常驻内存。视频时钟在 0.25×–4× 变速下跟随实际 PCM 消耗（无声视频跟随会话时间）。

## 7. 剧情存档、历史跳转与回退

当前检查点格式和计划中的剧情回放采用不同的恢复契约。

- **当前存档**　`REELCHK2` 记录剧情数据和恢复信息。`CheckpointLoad` 初始化候选会话，依据当前脚本恢复。`std.random` v2 资源用 8 字节小端数据保存位置，无对象图引用。旧版随机流描述和不兼容的脚本变化可能导致恢复失败。独立的精确 VM 快照接口使用格式 10 记录单字节寄存器索引、执行状态、任务栈、开放捕获、装箱整数、原生随机状态、固定的实例布局和每个观测来源的单份弱订阅。快照保留活跃观测者的调度顺序，不会让废弃的观测者继续存活。未发布的批次在恢复后用保留的输入重新准备，临时索引中的对象标识只在原堆有效。
- **v2 目标**　`StoryRunner` 将在同一会话内从章节入口数据和已记录的决策重放剧情。定位期间跳过瞬态演出，提交时协调舞台与音频。`story.record` 与这套回放机制尚未实现。
- **持久数据**　`persistent` 独立于各剧情槽位，回退后仍然有效。

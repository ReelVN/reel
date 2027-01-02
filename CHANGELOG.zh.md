# 更新历史

[English](CHANGELOG.md) · 简体中文

## 未发布

- UI 节点新增四边 `padding` 元组、`background` 线性渐变（`linear_gradient`）、通过 `reel::box_shadow(...)` 构造的 `box_shadow` 阴影，以及 `pointer_events`（`"auto"` 或 `"none"`）。舞台动画（`tween`、`motion`、`keyframes`）现已支持颜色属性与图像滤镜参数（`saturation`、`brightness`、`color_offset`）。
- Aside 支持 `while let`，可用 `reel api-schema` 导出 JSON 接口说明。请将书写方向和弹窗位置改为蛇形命名，定长属性改为元组，停止音频的参数改为 `fade_out`，并将 `owner` 放在参数末尾。迁移后重新编译剧本。
- Rust 宿主可从 `Vm::respond_derive` 获取提交派生属性消耗的工作量。字典查询、索引重建和响应式更新计入虚拟机的时间片预算。
- Rust 宿主构造 `StorageJob::Save` 时，`record` 字段改为传入 `Box::new(record)`。磁盘上的存档格式不变。
- 使用 `reel render` 无需打开窗口即可生成 PNG 截图或检查 JSON 格式的舞台布局。GPU 不可用时由软件渲染器生成近似预览。
- 原生播放器按需加载未启用语言的译表，并限制译表大小。桌面播放器检查 MP4 文件头，视频尺寸上限为 3840×2160。支持检查符号链接的平台会拒绝散装资源路径和翻译目录中的符号链接。
- 剧情跳转会跳过已被替换的媒体和中间动画计算。同一会话的回滚仍校验目标状态，外部存档保留逐事件校验。
- 视频转换会检查文件头，只接受能识别的单文件容器格式，并在调用 FFmpeg 前拒绝播放列表和流媒体清单。
- 桌面端使用 `reel run --watch` 可在编辑后自动重新构建并回到兼容的剧情交互位置。构建失败或启动出错时保留当前运行的游戏。
- Aside 语言服务器现已支持符号重命名、代码折叠、工作区符号搜索、文档链接和快速修复。
- 编译器和语言服务器会提前检查不支持的语法、无效 UI 属性和缺失的资源。可使用 `reel check --fix` 为内容未变的项目源码应用结构化修复。
- 对象槽和根槽退役后，不再减少 Aside 虚拟机可同时持有的对象和根的数量。
- 剧情跳转时分批还原大型存档改动。取消跳转会恢复自动播放延迟，并解除本次跳转新增的集合只读限制。应用改动前会拒绝无效的存档键和冲突的对象映射。

## 0.5.3 — 2026-12-31

- 窗口配置签名有变动，请使用配套播放器重新构建游戏及补丁。
- 桌面游戏可以控制客户区光标的显示和空闲自动隐藏，申请窗口置顶或最小化，并在失焦时暂停会话时钟和媒体。调用前请分别检查窗口能力。
- 修复历史跳转或读档时，因章节状态中内容相同的字符串在重放时分开存储而误报 `chapter state changed` 的问题。

## 0.5.2 — 2026-12-28

### 升级步骤

- 请重新导出游戏和补丁，并使用配套播放器。1.0 发布前，ASB、Aside 字节码（B01）、RPK 和 RTP、着色器载荷及 Web 清单统一使用第 1 版。CLI 在 `b01` 下报告字节码限制。现有剧情存档和系统数据格式不变。
- 请从项目配置中删除 `[vita].script_memory_mib`。脚本堆由播放器管理。
- 原生播放器现在按槽位生成易读的 `.save` 文件，设置和解锁进度单独放在 `saves/system/`。已有的哈希名称存档需要单独迁移。

### 章节与存读档

- 对白历史超过行数上限时只移除超出的行。在字节预算充足时，读档后保留的最近对白与存档时一致。
- 读档和历史回跳时，复用未发生变化的章节状态摘要。脚本任务按调用深度扩充栈空间。读档失败时会区分游戏不符、剧情版本不符和章节入口不可用等原因。
- 读取长章节存档时，在重放过程中回收临时脚本对象。经过已经播放完的视频时，无需启动解码器或提供封面。
- 读档和历史回跳时及时释放已停止的声音，避免两句对白之间连续切换音效占满播放槽位。
- 读档时，剧情状态在对白期间发生修改也能保留共享的字符串和字节串，粒子控制句柄会随场景恢复，存到片尾的循环视频可以继续播放。

### 图片与播放

- 新增 `image_strip`，可将一组普通图片横排成全景或竖排成片尾字幕。可以用舞台动画移动卷轴，也可以放在 `scroll` 中供玩家拖动。
- 原生播放器使用 libwebp 将静态 WebP 图片直接解码到预留的 RGBA 缓冲区。`resources.toml` 的 WebP 规则可用 0 到 100 的整数 `quality` 指定有损颜色质量，透明度始终无损。图片和遮罩省略此项即为无损。Vita 导出和播放根据存储尺寸估算临时内存，`check_vita_webp` 不再需要文件头样本。
- 桌面播放器减少了长音频一次性解码的内存开销，并按显卡支持的纹理尺寸上限加载全景图。
- Vita 导出会分别检查裁边后尺寸、编码输入和 WebP 解码工作区。横移背景等大图可以保留细节，无需统一限制长边。

### Vita

- Vita 批量绘制新字形，并行处理大纹理上传前的像素转换。存档和系统数据写完后只同步一次，再替换原文件。
- 改善 Vita 播放视频、滚动场景和图片遮罩转场时的流畅度，游戏资源无需重打包。播放器在各平台统一提供紧密排列的 RGBA 行，移除 Vita 专用的 `reel_render::vita_artwork` 分配函数。
- Vita 和其他播放器一样使用 sRGB 纹理采样，暗场图片能保留更多阴影层次。
- 修复 Vita 在游戏没有可选的 `patches/` 目录时启动失败的问题。

## 0.5.1 — 2026-12-26

### 项目迁移

- 存档改用章节入口数据与决策记录，移除 VM 逻辑恢复与 `REELCHK2` 格式。通过 `story.play` 和 `story.record` 运行普通函数。游戏包需要重新构建。旧存档以及 `root`、`state`、`flow`、`point`、`run_flow` 声明不再支持。
- `story.configure(game_id, story_ver, context, resume)` 配置剧情标识、实时建场和标题读档后的入口。`story.play` 接受 `"app::chapter"` 等带模块路径的章节名。章节存档保留纯数据类及响应式状态，包括对白等待期间的修改。`persistent` 将类字段读回为普通字典。与章节共享的模块表及其别名只读。建场若等待呈现草稿帧，读档会拒绝本次跳转。
- 移除 `reel dev`。先用 `reel build --pack` 打包，再用 `reel run` 运行。只改剧本时执行 `reel build` 即可。可用 `--entry` 指定入口。素材或字体子集变动后重新打包。不同平台和构建配置分目录输出，播放时直接读取成品资源。
- 使用 `reel tl extract` 和 `tl/<语言>.jsonl` 翻译工程或发行包。原生播放器也会发现补丁里的译表。`tr` 接受可选的 `id` 和命名参数 `params`。移除内联翻译字典、Fluent 文件和 `localization::load`。
- 本地构建使用 `--pack` 时会打包 `resources/tl` 和目标平台对应的译表。JSONL 译文用 `null` 表示刻意留白，空字符串仍会回退。
- 脚本与宿主声明统一使用小写 Aside 类型名。`Bytes`、`Future`、`Set`、`Range`、`Iterator` 和 `Binding` 依次改为 `bytes`、`future`、`set`、`range`、`iterator` 和 `binding`。缓冲区用 `text_buffer` 和 `byte_buffer`。编辑器仅补全运行时支持的内置类型，去掉未实现的 `AsyncIterator` 提示。
- 已编译的 Aside 程序与 ASB 包需要按 B02 重新构建。解释器只接收新的 32 位编码，每个函数最多使用 255 个寄存器。Rust 字节码生成端的 `MemberGet` 和 `MemberSet` 分别更名为 `GetFieldIC` 和 `SetFieldIC`。移除 `Clear`、`Clear2` 和 `Clear3`。循环重绑用 `LoadUninit`，离开作用域时用 `CloseUpvalues` 关闭捕获，`await` 挂起前给已失效的槽写入 `null`。数组字面量按源码顺序逐项追加，元素检查失败时停止求值。

### 资源与发行

- 发行资源按类别写入 `image.rpk`、`audio.rpk`、`video.rpk` 和 `data.rpk`，仅在超过平台硬上限时分卷。可在 `distribution.toml` 设置 `game_id`，保持工程迁移前后的标识一致。删除 `--pack-bytes`。
- 打包和导出复用未变资源卷和条目。图片、音频和字体子集在工作区上限内并发转换，覆盖 Web 媒体。音频计入 ID3v2 封面。删除 `prepare-resources` 和 `clean --resources`，`reel clean` 清理 `build/`。
- 图片统一重新导出为无损 WebP，可配置缩放和透明裁边，布局沿用原图尺寸。`ResourceRegistry::register_image` 直接接收 RGBA8 像素，去掉格式参数。内存图片、`stage.capture` 与存档缩略图使用裸 WebP。移除旧纹理、图集和瓦片配置及 `prepare-image`、`prepare-texture` 命令。
- 打包和导出统一把独立音频转为 Ogg Opus。原生播放器需要重新导出游戏，Web 播放需要支持 Ogg Opus 的浏览器。
- 原生播放器按文件名 ASCII 升序挂载游戏目录和 `patches/` 下的 `patch*.rpk`。替换资源导出时使用原游戏的 `game_id`，标识不匹配会中止加载。请重新导出 REELPAK 3 与 Web 清单第 4 版。原生卷可对普通数据整项使用 LZ4 压缩，媒体、译表和原文仍可直接定位读取。
- 特效和遮罩资源需要重新导出。REELSHD3 为每个着色器存储一个片元程序，并将 WGSL 动态 uniform 与可复用的纹理和采样器绑定分组。
- 请为 ASB 5 和 B02 修订版 4 重新导出游戏。包内入口索引和发行配置采用 postcard，CLI 报告入口函数索引并移除 JSON 解析上限。原生和 Web 播放器首次执行函数时加载函数体，缓存淘汰后仍可访问类定义。Rust 宿主使用 `VerifiedProgram::decode` 加载完整字节码，使用 `VerifiedProgram::decode_directory` 按范围读取。
- 播放器通过 128 KiB 页缓存从 `game.rtp` 按需读取对白。请重新导出包含未压缩原文池的游戏包。
- 发布版对白引用改用两个 32 位字节数。每个外置 UTF-8 文本池上限为 4 GiB 减 1 字节。内联文本、字节串和元组常量使用定长堆切片。已验证的函数直接持有指令，Rust 宿主可直接读取，移除指令页缓存。

### 章节与播放

- `reel check` 和编辑器会标出无效的字面量章节名及章节签名。跨模块读档时仍按原始调用模块定位本地章节。`story.record` 回调可以在章节外复用。章节内的录制结果单独复制。读档建场时禁止修改当前窗口或语言，章节内禁止使用可变静态字段。`story.play` 调用方可以捕获建场或章节抛出的错误。只读字段组成的共享实例可以提供数据和函数。
- 章节可共享模块表中的文字渐变等不可变值。共享表赋给章节状态后仍保持只读，读档时可继续使用。不支持的共享数据会在报错时标明所属模块变量。
- 读档时可以等待本地任务完成，`Speech.revealed()` 仍会返回原对白句柄，可以继续链式调用。重放出错会指出不一致的事件或出错的剧本位置。
- 持久数据与章节读档会先恢复字符串和字节串键，再建立字典索引。修复较大进度表和设置表读回后按键查不到值的问题。
- 章节可以用 `await stage.geometry(...)` 定位文本光标和浮层。读档会保留测得的边界、变换和光标位置。
- 剧本出现致命错误时，播放器会一并列出章节和实时建场内部出错的源码位置。
- 读档时，已记录的时钟等待会同步恢复刻数和已用时间。后台计时不再中断读档。
- 章节建场和重放时可以单独调用 `game.configure(text_speed: ...)` 调整文字速度。读档失败会保留当前速度。
- 长章节读档时会及时释放已经停播的音乐。同一资源的多次播放分别恢复各自的位置，对已完成的媒体等待点再次使用 `await` 会得到原先的结果。
- 读档时可以复用自定义特效和着色器遮罩的编译结果，并为载入的场景重建参数。
- `audio.duck` 支持同一段语音同时压低背景音乐和音效。重复设置只更新对应的播放组合，读档后继续播放的音轨保留压低效果。
- 剧情跳转等目标音频位置及后续队列准备好后再切换音乐。Rust 宿主可用 `AudioActivityService::prepared` 查询待播放音轨。流式读取途中暂停或调速，下一条符合条件的音轨会被唤醒。
- 修复等待最后一批粒子播放完毕时剧情卡住的问题，包括窗口暂停后恢复的情况。
- 修复多任务下存档可能读取其他任务的局部变量或发生栈越界崩溃的问题。

### Aside 与编辑器

- 没有最终 `else` 分支的独立 `if` 语句后，可以另起一行直接写数组或带括号的表达式。
- 编辑器和编译器会指出直接丢弃 `playback.at(...)` 或 `playback.started()` 结果的调用，并提示如何等待。寄存器超限错误会列出槽位占用，并提示如何拆分过大的函数。
- 使用字面量键的大字典不再为每项预留两个寄存器。常量表保留整数键与字符串键的类型。
- 编辑器按所选目标平台报告音频和效果错误，包括导入的着色器函数中未保存的改动。
- 修复 Aside 具名实参顺序与形参声明顺序不同时按位置错误绑定的问题。

### 渲染与诊断

- Windows 发行播放器将运行时致命错误记录到可执行文件同目录的 `last-error.log`，同时保留标准错误输出。
- 两个渲染后端按尺寸和格式复用离屏目标。GXM 使用线性布局和 sRGB 输出，移除实验性分块布局和旧输出开关。`reel-dev perf prepare` 删除 `--cache` 和 `--source-atlas`。固定帧报告保留完成耗时、串行绘制计时和内存记录，移除逐目标跟踪。
- 帧末绘制组的裁剪范围不再影响整帧淡化。渲染目标预算紧张时，WGPU 选择截图画质会把对齐后的读回缓冲计入用量。
- 特效反馈只在呈现成功或无窗口提交获接受后更新。拒帧不再影响下一帧，也不会上报呈现成功。
- WGPU 按帧上传动态着色参数。原来逐特效分配的缓冲及其统计字段 `EffectInputPlans::idle_target_bindings_released` 已移除。
- 舞台合并同一字段的重复修改，并同步更新共享依赖。Rust 宿主将 `Heap::watched_changes()` 收入待处理更新，在应用前调用 `accept_changes()`。脚本成功写入时解除属性占用。已删除原有 512 项变更游标和逐字段写入版本表。
- `reel-dev perf report` 直接汇总播放器采集结果。删除旧 `frame-cost`、`render-cost`、`perf verify` 及 Cargo 包装命令。`package-size` 报告加载时的字节码和归档体积，无需遍历分页函数体。Vita3K 使用模拟器设置中指定的存储目录。
- 编译器和 `package-size` 现在把共享程序头计入常驻内存，VM 加载时只计一次。
- 编译器和 UI 测量改用 Cargo 直接运行，删除 `reel-dev compiler-probe` 和 `reel-dev measure` 包装命令。具体命令见[仓库工具](crates/reel-dev/README.md)。
- 性能采集保留帧提交间隔、实测阶段耗时和内存采样。删除 `--vm-timing`、Rust 性能开关、请求字段 `vm_timing` 和过时的解释器报表。旧采集请求需用 `reel-dev` 重新生成。
- `reel-dev package-size --resources` 直接报告已挂载索引的实际容量。移除了按旧加载器布局推算的 Vita 内存数据。

### Rust 宿主

- Rust 宿主直接调用 `Game::sync` 时，虚拟列表布局引发的脚本任务会及时唤醒，待构建的行可在当前帧完成。
- Rust 音频宿主在 `AudioActivityRequest` 中直接传入 `scope`，通过 `Playback` 排入后续片段。活动服务移除所有者注册与回收回执，PCM 占用以共享预算池为准。
- Rust 宿主现在为 `ReadRequest` 提供已分配的 `OwnedBytes` 目标缓冲。`BudgetPool` 通过 `try_reserve(domain, bytes)` 与 `release(domain, bytes)` 管理物理存储，报告当前字节数和同时占用峰值。
- `DecodedSound::new` 接管 `Vec<Frame>` 并接收共享预算池。`AudioActivityService::new` 接收槽位数。`VideoLimits::budget` 覆盖解码工作区、画面和 PCM。视频解码器提供共享的 YUV 存储，并通过 `AudioFrames::new` 返回 PCM。
- `GpuLimits::resource_bytes` 限制常驻纹理，`target_bytes` 限制渲染目标和截图读回空间。每轮上传量由 `image_upload_bytes_per_prepare` 控制。移除 `transient_bytes` 和 `Usage::transient` 字段。`PixelDemand::new(resources)` 对空列表返回 `None`。
- `PresentationBridge::new` 接收候选帧数量上限并直接返回桥接对象。导出几何、分发指针事件和设置输入门控不再需要字节预算。单独保留候选帧标识无法让已丢弃的帧重新获得呈现资格。
- `ReadDeadline::default()` 创建共享调度提示，暂停时清除期限。至多 4096 个客户端资产请求可以等待取回或取消。`DescribeRequest`、`ReadRequest` 和 `IoEvent` 不再携带完成额度。接纳的操作保留队列位置，直至取出终态事件。
- `ResourceRegistry::new(max_resources)` 限制资源数量，`register(version, data)` 共享生产方的载荷。`ResourceData` 直接接收 `OwnedBytes`，移除 `OwnedResource` 和 `PixelReservation`。可重载图片释放 CPU 像素后仍保留原身份。
- Rust 宿主用 `source.compile(resources, info, transitions)` 编译实时帧，用 `RetainBuild::new(frame, root)` 保留绘制，用 `restore_begin()` 恢复归档，用 `ResourceSnapshot::capture(leases)` 建立资源快照。跨帧保留按命令数和工作量分步。`RenderFrame::storage_bytes()` 按需统计存储。移除 `FrameBuild` 分步接口和 `PlayerOptions::frame_bytes`，帧上下文文本改用 `String`。
- Rust 渲染器从绘图和遮罩借用 `Commands`，用 `at`、`get`、`slice` 或 `iter` 读取载荷。外部绘制改用 `FrameDraw::External`。
- 拒帧后播放器保留已接受的命中几何。宿主可调用 `Player::set_accessibility_active` 启用无障碍支持，通过 `RenderRootSignal::Accessibility` 接收已接受帧的 AccessKit 更新，并用 `Player::access_event` 提交请求。
- Rust 的 `AssetLoader::read` 仅接收路径，`poll` 直接返回 `OwnedBytes`。资源读取和截图结果在一轮内将缓冲区交给 VM，截图宿主通过 `Step::Captured` 交付 `OwnedBytes`。Web 播放器与原生宿主读取同一份 RPK 文件索引。
- Rust `Session` 统一推进脚本、阅读与舞台。播放器持有输入、呈现和媒体服务。会话诊断改为运行普通 Aside 场景。
- 在原生处理函数旁声明宿主重放策略。Rust `NativeBinding<I>` 接收处理函数类型，导出签名、文档和策略。已有 `#[native]` 函数的默认策略为 `Pure`。

### VM 与内存

- Rust 宿主在可编辑和已验证的字节码中统一使用函数内的 `Vec<Descriptor>`。移除 `SharedDescriptors` 和 `DescriptorSequence` 类型。
- 用 `Heap::configure_host_properties` 替换 `Heap::try_write_host_properties`。预算用尽时，宿主需要保留返回的批次作为 GC 根，并用相同输入继续执行。`commit_property_batch` 只接收批次和工作预算，提交准备阶段已记录的值。
- 删除 `NativeContract` 和 `NativeSupport` 上未生效的 `standard_derived_commit` 字段以及两个 `compact_derived_*` 计数器。`derived_starts` 和 `derived_outputs` 统计实际执行次数。
- `Heap::derived_is_current` 只接收输出。`derive` 刷新失败或取消时保留原订阅。同一对象的多个字段共用一次订阅。若最后一个使用者在任务派发后、回调开始前解绑，刷新结果也将丢弃。
- `Heap::alloc_record` 不再接受 `Dict` 和 `Instance`。字典用 `alloc_dict` 或 `alloc_ordered_dict` 创建。实例的 `ObjectInfo::len` 只统计继承字段和自身字段，通过 `instance_field_value` 和 `instance_field_write` 读写。
- VM 为每个任务使用一个值栈，可用 `VmLimits::max_stack_values` 限制栈大小。删除 `FrameSlots` 和根区间接口。宿主通过 `Vm::gc_step` 推进 VM 回收。
- Aside 值现占 8 字节。宿主通过 `Heap::int` 和 `Heap::as_int` 处理完整的有符号 64 位整数，通过 `RootHandle` 交换对象标识。
- 移除精确 VM 快照接口和 `aside_std::register_snapshots`。`Value` 和 `RootHandle` 不再实现 serde 接口。宿主校验器改用 `HostPropertyValidator::new(callback)`。随机流使用第 2 版 `std.random` 描述符，保存 8 字节原生状态。
- 脚本默认值在函数入口求值。B02 使用 `ParameterDefault::Inline` 替代默认值函数编号。原生注册使用常量默认值。请重新编译字节码包。
- VM 切片按缓冲区实际扩容和类实例布局计费。堆会统计捕获变量的存储单元和故障对象占用的空间。超过配置的栈上限时报告 `WindowCapacity`。显式 GC 字节上限对首个待释放载荷也生效，宿主可用 `Heap::gc_budget()` 处理较大的分配。
- 堆配额现计入数组和缓冲区的预留容量以及字典索引占用。弹出最后一个数组元素时释放底层分配。
- 修复增量垃圾回收期间切换任务可能误回收其他脚本仍在使用的值的问题。

## 0.5.0 — 2026-12-23

### 升级前须知

- **换用新版播放器时，所有 0.4.20 的 ASB 包都需要重新导出。** 这些包包含全部原生声明，即使游戏没有视频也会受到 `reel::video::play` ABI 升至 2 的影响。已发行的游戏可继续使用自带的播放器。
- **导出前先更新脚本。** 将类型注解和宿主签名中的 Aside 类型 `table` 改成 `dict`。旧名不保留别名。删除 `assets.prefetch(...)` 和 `scope.prefetch(...)` 调用。构建时不再预测图片路径或写入预测计划。
- **新版播放器无法读取旧版剧情存档。** `REELCHK2` 将语音、立绘和备注保存在对应的历史行中。`persistent` 中的设置与解锁记录不受影响。剧情存档格式独立于 ASB 包和原生 ABI。

### Aside 脚本与舞台

- `dict` 的插入顺序、修改方式、键规则、点访问、结构记录、展开语法和内存预算均保持不变。自有键仍优先于同名方法。
- 整段文字逐步显现时，用 `await stage.geometry(text_node)` 取得已接纳画面的布局，读取其中的 `reveal_caret`，就能把等待标记放在已显现文字的末尾。尚未显示文字时该字段为 `null`。`text_caret` 仍指向全文末尾。
- 视频支持 0.25 至 4 倍速。用 `movie.play(rate: 2)` 以双倍速开始播放，或调用 `playback.rate(value)` 立即调速。音高随速度变化。
- `keyframes` 对单个字段最多支持 256 个关键帧，对两个字段最多支持 128 个。每段动画仍以 256 个字段值为限。传给 `texture()` 的特效纹理路径可以跨越多个虚拟机读写块。
- `Dialogue.clear`、`Choice.select`、页面栈方法和 `Completion.resolve` 等结果对象方法改为由类型共享的只读方法。动态改写会触发 `ReadOnly`。回调需要再次使用同一函数对象时，请保留第一次读取的值。
- 在选项处或对白结束后读档，最近显示的整组对白会保留 `read` 状态。已清空的页面保持空白，仍在等待的对白可以继续接收推进输入。
- 关闭 `saves.track_history` 会立即释放保留的历史跳转点。

### 编辑器与构建工具

- 每个候选模块只应用一次别名映射。分组导入会保留请求的导出名称。
- 尚未写完嵌套调用时，补全和签名提示会识别命名参数和可变参数。展开元组后，后续参数的位置按元组长度计算。展开长度未知时，编辑器仍提示明确指定名称的参数，避免猜测后续位置。
- 编辑器可补全 `image`、`video` 的 `alpha_layout` 和 `scroll` 的 `content_align`。通过别名导入参数类型时，悬停提示也能显示对应重载的默认值和说明。
- 绑定方法作为参数传递、被闭包捕获或由分支选出时，类型推断会跟踪它可能修改的对象。点访问和等价的字面量下标现在指向同一字段，包括含转义字符的字符串键。通过动态键写入后，编辑器会清除过时的字段类型提示。
- 加载已编译的脚本时，如果原生函数缺失或 ABI 不匹配，错误会指出符号和脚本要求的版本。宿主提供了其他版本时，错误也会列出该版本。
- 桌面播放器即使位于作者工程内，也从导出的游戏目录读取数据。请用 `cargo build --locked --release -p reel-player --bin reel-game --features desktop-release` 单独构建 `reel-game`。
- 桌面预编译包提供 Windows x64 和 Linux x64 两个版本。macOS 用户可[从源码构建桌面工具](README.zh.md#从源码构建)。

### 播放与资源使用

- 播放器在模态页打开时加载页面图片，在控件选用皮肤时加载对应图片，在保留旧画面后加载转场遮罩。首次切换可能需要等待尚未缓存的图片。播放器仍会复用最近显示的图片，并加载当前虚拟列表和瓦片窗口内的资源。
- 驻留池剩余额度不足 8 MiB 时，小型转场也可以启动。复制旧画面时按需申请空间，失败或取消时释放尚未完成的副本。
- 桌面与 Android 播放器按需启动图片解码线程。并发上限取可用 CPU 并行度的一半，向下取整，最少为 1，最多为 32。桌面 PNG 解压辅助线程也计入这一上限，并共用临时内存预算。
- 桌面与 Android 播放器按实测 CPU 准备耗时调整图片和纹理的上传批次。目标耗时为屏幕刷新周期的四分之一，刷新率未知时按 60 Hz 估算。批次初始大小为 4 MiB，桌面端最多增至 64 MiB，Android 端上限为 4 MiB。只要内存允许，一批至少能处理一整行。
- 原生 WGPU 播放器收到内存不足通知时，会回收空闲的 CPU 和 GPU 缓存，并暂停可选的图片准备工作。未提供这类通知的平台继续按预算回收。
- 视频片段的结束时间超出片长时，原生播放器会在片源结束时完成播放或重新循环。解码器未提供片长时，以最后一帧画面和最后一个音频采样中较晚结束的一项为准。
- 原生音轨淡出时会取消待交付的解码任务，已提交的音段仍可在淡出期间播放。迟到的结果不再把正常停止误报为失败。
- Web 端调整音轨音量时，正在进行的淡入或淡出会继续。音轨淡出时会拒绝追加音段，声音先播完或脚本暂停时均返回 `Stopped`。系统挂起会保留剩余的淡出时间。
- Web 端截图在 GPU 回读后可以完成 PNG 编码，等待 `stage.capture(...)` 的脚本能继续执行。
- 截图与窗口绘制可以同时准备。两者共用图片时只上传一次，各自取消不会丢掉另一方的进度。设备回收空闲资源后，若仍超预算且没有在途工作可释放容量，截图会返回失败。

### Rust 接入与迁移

#### 导出与启动

- 各平台统一用 `reel_cli::distribution::export` 导出。指定 Vita 运行时会生成 VPK，只导出游戏数据时传入 `runtime: None`。`ExportOptions.output` 用 `Some(path)` 指定目录，传入 `None` 则采用平台默认目录。`Runtime::resolve(target, None)` 可查找已安装的运行时。已移除 `export_vita` 和 `Runtime::default_for_target`。
- 将 `reel_cli::playback::standalone` 改成 `reel_player::platform::desktop::run_release`，参数不变。运行 `reel-diagnostic`、`reel-session-host` 或调用它们的 Rust 启动函数时，需启用 `reel-player` 的 `diagnostics` 特性。原生 GPU 测试会自动启用该特性。同步字体加载函数 `reel_player::fonts::load` 仅供诊断程序内部使用，游戏继续异步加载字体。
- 向桌面和 Vita 的 `run_story` 及 `reel_cli::playback::launch` 传入 `reel_player::distribution::FileStory`。用 `LoadedDistribution::into_file_story(target, prepared)` 或 `reel_cli::playback::load` 加载 ASB。即使指定了散文件覆盖目录，默认存档位置仍由 ASB 所在目录决定。
- 文件来源和资源额度从 `PlayerOptions` 移至 `FileStory.files`。源码预览的 `prepare_story_assets` 返回 `FileAssets`。调用 `FileAssets::open` 时一次性移交文件选择。
- `AssetOptions` 现在只包含预算。将原有的 `root` 传给 `target.directory(root)`，再把得到的目录交给 `Assets::directory(options, directory)` 或 `DirectoryIo::new(directory, prepared, limits, wake)`。没有预处理文件时传入空映射。
- `Assets::packaged` 和 `PackIo::open` 接收 `reel_player::assets::ArchiveOverlay`，可选 `None`、`Loose(directory)` 或 `Prepared(files)`。最后一种取代 `PackIo::selected` 和带归档参数的 `Assets::selected`。只有精确文件映射时用 `Assets::selected(options, files)`。

#### 会话与存储

- 直接向 `SessionUi::new(session, assets)` 或 `AsideSessionUi::from_compiled(session, story, locale, limits, assets, catalogs)` 传入挂载好的 `Assets`。语言索引可为空。已移除事后设置资源的方法。运行源码时，启用 `reel-engine/authoring`，先调用 `source::compile_story`，再调用 `from_compiled`。已移除 `AsideSessionUi::from_source`。
- 使用 `SessionVm::story_for_entry(initializer, entry)` 共享当前已编译的程序、续接表、效果和源码语言目录。该入口取代 `effect_products()`、`SourceCatalogs` 及其读写接口。外部语言目录通过 `set_catalog_loader` 接入。
- 使用 `StoryRuntime::new(driver, Some(service))` 安装 `SaveService`，无需存储时传入 `None`。将配置好的运行时传给 `Player::new`。已移除 `with_saves`、`set_saves` 方法和 `RuntimeSaves` 类型。
- 挂载前调用 `StoryRuntime::with_media_for_all_sessions(factory)`，为首个及后续会话创建独立的媒体后端。该方法替代 `AsideSessionUi::with_media_for_all_sessions`、`StoryRuntime::set_media_factory` 和 `StoryRuntime::with_media_factory`。只为单个会话安装后端时使用 `AsideSessionUi::with_media`。
- `QueueLimits.max_bytes` 同时用作检查点捕获上限和存储读取预留量。将 `CheckpointCapture::finish` 返回的 `CapturedCheckpoint` 移入 `StorageJob::Save`，调用 `SaveService::submit(id, job)` 时无需再估算字节数。已移除 `CapturedCheckpoint::shared_record`。
- 在同一个候选会话中推进 `CheckpointLoad`。读档失败或中止时，一并丢弃游标和候选会话。`CheckpointDataRestore`、`RestoredCheckpoint`、`CheckpointResumeCursor` 和 `SessionVm` 上单独恢复数据、资源及调用帧的方法已转为内部接口。
- 重建存档调用帧时，`CheckpointLoad` 会按虚拟机报告的最低工作量和分配额度重试，避免小预算下读档停滞。`NativeBudget::Exact` 仍严格限制原生工作量，下一步最低需要量由 `required_work()` 返回。
- 用 `SessionVm::remember_dialogue` 替代 `SessionVm::set_history_points` 和 `SessionVm::capture_history_begin`，用 `SessionVm::history_jump` 替代 `CheckpointRecord::history_jump`。仅在确认切换到恢复后的会话时，将返回的 `HistoryJump` 交给 `SessionVm::adopt_history_jump`。

#### Aside 编译器、编辑器与虚拟机

- 脚本映射类型的接口统一使用 `Dict`，例如 `ObjectKind::Dict`。类型诊断使用 `dict`。原有的 `MissingKey` 和 `UnhashableKey` 故障分别显示 `missing dict key` 和 `unhashable dict key`。`Heap::host_fields` 不再列出共享的宿主方法。
- 解析器改为实现接收 `CanonicalImport` 的 `ModuleResolver::resolve_canonical`。处理源码导入前先调用 `canonical_request`。发现模块时使用 `canonical_import` 和 `module_candidates()`。已移除 `ModuleResolver::resolve`、`MemoryResolver::resolve_import` 和 `canonical_module_path`。
- `Api.globals`、`aside_std::prelude()` 和 `AnalysisOptions.hosts` 共享 `Arc<[ExternalSymbol]>`。组装好向量后用 `.into()` 转换。调用一次 `Api::environment()` 后，可在返回的环境上查询 `member`、`is_subtype` 或创建项目解析器。
- 通过 `aside_lsp::HostContext.environment` 统一传入全局名称、模块和具名类型。用 `aside_compiler::semantic` 的 `ExternalType` 和 `ExternalMember` 分别替代 `aside_lsp::NamedType` 和 `aside_lsp::HostMember`。
- `aside_compiler::editor::analyze_project` 改用 `SourceModule<&Parse>`，已移除 `EditorSource`。保留模块路径和版本，将借用的无损语法树填入 `source`。严格编译仍使用 `SourceModule<Arc<str>>`。
- 在编译器的 HIR 中，用 `Form::Arguments(ArgumentLayout)` 匹配实参列表，用 `ArgumentSlots` 追踪位置参数和命名参数。字典展开与原生函数签名冲突时，会在实参求值后由运行时绑定处理，脚本可以捕获该错误。
- 用 `hir::ExternalTarget` 和 `ExternalBinding.target` 替代 `lowering::ExternalTarget` 及分开的 `node`、`symbol` 字段。直接提供原生链接时，请保持 `AnalyzedModule::external_bindings()` 的顺序，每个目标至多提供一次。`aside_host` 高层编译接口会自动完成这些步骤。
- 直接构造 `RuntimeSupport` 时，按 `NativeId` 顺序填写 `natives`，与程序注册项一一对应。`aside_host::runtime_support` 可按任意顺序接收宿主的完整声明，并生成该表。将 `aside_host::reference(&contract)` 改成 `contract.reference()`。
- 原生函数缺失或 ABI 版本不匹配时请匹配 `DeclarationError::Unavailable`，参数或默认值不匹配时请匹配 `DeclarationError::Signature`。自行维护分派表时，可在加载阶段调用 `aside_std::StandardNative::resolve(symbol, abi_version)`。调用 `dispatch` 时只传入同一程序中对应的调用票据。
- 初始化函数或剧情入口的元数据无效时，`CompiledStory::validate` 返回 `source::InvalidStoryEntry`。加载剧情时，将 `AdapterError::Source(_)` 改为 `AdapterError::StoryEntry(_)`，在编译源码时处理 `source::SourceError`。
- VM 任务因硬容量限制受阻时，每个受阻步骤在垃圾回收后重试一次。错过分片时限或切换到其他任务不会再导致反复重试。可用 `ResourceBlocked::progressed` 和 `SessionVm::begin_collection_for_block` 采用相同策略。普通宿主调用等待响应时，`SessionVm::step_reactive` 返回 `Some(SessionStep::Idle)`。
- 测试若使用 `aside_vm::bytecode::fixtures`，请在 `[dev-dependencies]` 中为 `aside-vm` 启用 `test-support` 特性。
- 请用 v3 格式重新捕获精确执行快照（`VmSnapshot`）。恢复时的 `max_continuation_values` 和 `max_arguments` 须与捕获时一致。虚拟机将拒绝 v1 和 v2 快照。ASB、`REELCHK2` 剧情存档和逻辑恢复使用的版本 1 `ResumeTable` 均不受影响。
- 通过 `ResumeCaptureCursor::descriptor` 读取存档中的流程键，也可保留传给 `verify_plan` 的描述符。已移除 `VerifiedResumePlan::descriptor`。恢复计划上的 `allocated_bytes()` 仅统计该计划独占的调用帧索引空间。

#### 资源与工作队列

- 图片、字体、着色器和图集的描述符计入挂载时的资源元数据预算。视频帧描述符和原生视频的画面队列槽计入视频内存预算。用 `ResourceLease::from_owned` 创建独立的不可变资源，需要按版本管理槽位时用 `ResourceRegistry`。
- 调用 `Assets::{request, request_version, request_encoded}` 时处理返回的 `Result<LoadId, RejectReason>`。遇到 `Busy` 时等容量释放后重试。挂载关闭后，新请求返回 `Unavailable`。`Assets::needs_poll` 表示当前能否推进服务。即使服务空闲，也应保留请求编号，直至取走结果或取消请求。实现 `AssetLoader::read` 时返回 `Result<Option<u64>, String>`，以 `Ok(None)` 表示暂缓准入、尚未接收请求。容量恢复或加载器关闭时要改变 `AssetLoader::admission_revision` 的返回值。立即接收或报错的实现可固定返回零。
- 直接使用 `Assets` 时，每批请求调用一次 `maintain()`。领取资源租约时将 `poll(id)` 改为 `take_ready(id)`，领取原始数据时将 `poll_bytes(id)` 改为 `take_bytes(id)`。这两个方法各取走一份已完成的结果，不会推进其他请求。
- 直接驱动 `CatalogLoader` 时，在每批候选语言轮询前调用一次 `maintain()`。自定义加载器可在这里推进共享任务。VM 会自动调用该方法。
- 删除 `CompiledStory` 和 `reel_package::Products` 上的 `visual_plan` 字段。已移除 `visual_plan` 模块、`MAX_VISUAL_PLAN_BYTES`、`CodePackage::{visual_plan, take_visual_plan}`、`reel_cli::playback::select_story_image_hints`、`ImageSource::skin_paths`、`SessionVm::{visual_plan, predicted_images}` 和 `Vm::{wait_call_sites, plain_closure_function}`。
- 自定义 `AssetIo` 读取器通过 `Assets::with_io` 挂载，原方法名为 `Assets::with_image_executor`。所有平台共用图片解码器。已移除 `Assets::with_adapters`、公开的 `ImageExecutor` 和 `WorkExecutor`。协作式测试执行器改用自身的方法，启用 `test-support` 特性后从 `reel_core::test_support::work` 引入相关类型。
- 提交 I/O 请求时选择 `Normal`、`Visible` 或 `Realtime`。分段任务用 `Queue::requeue` 重新排队。已移除 `Priority::Prefetch`、`Queue::requeue_visible`，以及 `AssetIo` 和 `Queue` 的 `promote_visible` 方法。
- 调用 `Queue::check_capacity(bytes, priority)` 时传入请求优先级。将 `error.reason.retryable()` 改为匹配 `error.reason.code`。遇到 `Busy` 时等容量释放后重试，遇到 `Unavailable` 时等服务恢复后重试。队列禁用时返回 `Unsupported`，单个请求超限时返回 `InvalidRequest`。
- 用 `reel_core::budget::checked_bytes` 计算预留字节总数，用 `RejectReason::invalid` 构造无效请求的拒绝原因，分别替代 `queue::charge` 和 `queue::invalid`。
- `CompletionSlot` 的 `id` 和 `bytes` 字段已改为私有，用 `id()` 读取请求编号。为资源读取和图像处理预留完成记录空间时，用 `reel_core::budget::COMPLETION_BYTES` 代替 `test_support` 下的 `IO_COMPLETION_BYTES` 和 `WORK_COMPLETION_BYTES`。

#### 画面提交、布局与特效

- 调用 `Presentation<R>::render` 时，让帧构建函数返回 `Some((frame, receipt))`。每接纳一个新帧，`PresentationResult<R>::accepted` 只交还一次 `Some(receipt)`。只需确认是否接纳时，回执可用 `()`。
- `CaptureBackend` 实现方需提供 `cancel_capture_preparation(&mut self, frame: &RenderFrame)`。放弃尚未提交的截图时调用它。只撤销该帧的截图准备，已提交的工作保留到设备完成。
- `RenderBackend` 现在通过 `RenderFrame` 的租约准备资源。请移除 `upload`、`retire`、`RenderCaps.upload_limits`、`UploadBatch` 相关类型及 `UploadFinished` 和 `ResourcesRetired` 事件。由资源生产方调用 `ResourceRegistry::retire` 或 `ResourceLease::prohibit_new_leases` 关闭新租约。在途帧保留到设备完成。收到 `ResourcesAvailable` 时可继续准备，`RenderFinished` 表示帧提交已完成。
- 使用 `test-support` 时，通过 `ConsumerLimits` 的 `max_frames`、`max_events` 和 `max_fixed_bytes` 配置 `RecordingBackend`，用 `complete_render` 释放相应的在途帧。`NullBackend` 现为跳过呈现的单元结构体。
- `TransitionView` 现在借用画面与遮罩。为每个候选帧记录 `TransitionView::receipt(presentation_request)`，接纳时调用 `SessionVm::accept_transition(receipt, accepted_time)`。用 `TransitionAcceptance::Retain(id)` 替代 `take_transition_request` 和 `TransitionRequest`，将该编号传给 `complete_transition_request`。通过 `view.phase()` 读取阶段，`view.progress()` 读取缓动后的进度。`view.mask` 中可选的 `TransitionMask` 同时提供遮罩程序与参数。
- 用 `RenderFrame::accounted_bytes()` 代替 `reserved_bytes()`。其他原生 WGPU 宿主可以通过 `Renderer::set_image_upload_target(Some(duration))` 启用自适应上传。
- 曾用自定义资源输入上限同时限制截图的宿主，需要显式设置 `PlayerOptions.capture_bytes`。截图存储默认上限为 64 MiB，内置 Vita 发行配置保持 24 MiB。`capture_readback_bytes_per_poll` 仍控制每次轮询的回读工作量。
- 使用 `reel_ui::layout::flow` 时，将 `MeasureCtx` 传给 `measure_flow`，将 `LayoutCtx` 传给 `layout_flow`。实现 `FlowChildren` 时，用关联类型 `Widget` 和 `pod`、`layout_overlay` 方法替代 `measure` 与 `place`。填写 `NodeGeometry` 时，若尚未显示任何文字，请将 `reveal_caret` 设为 `None`。
- 向 `EffectProducts::decode` 传入按原顺序排列的定义字节和 `EncodedEffectBinding` 记录。`EffectProducts::bindings()` 返回函数和遮罩模板对应的 `EffectBinding` 引用。用 `mask.is_none()` 筛选普通函数，从 `definition.id` 读取内容标识。已移除 `binding_records()`。ASB 容器格式不变。
- 使用 `NativeBudget::Exact` 驱动 `keyframes` 时，按 `关键帧数 ×（字段数 + 2）` 预留工作量，计入每帧的字段值、时间和缓动。

#### 音频与视频

- 分别设置原生媒体会话的条目总数 `MediaOptions::max_items`、每条声音的待播音段数 `MixerLimits::max_queued_segments` 和并发声部数 `MixerLimits::max_sounds`。要保留原有的自定义上限 `n`，请将三项都设为 `n`。桌面端、Android 和 Vita 的原有容量不变。
- 向 `KiraMixer::start` 传入已停止的播放句柄或其他混音器的句柄时，返回 `false`。使用旧句柄启动播放或追加片段时，不再影响复用同一槽位的新声音。
- 将 `VideoRequest::rate` 和 `VideoOptions::rate` 设为 `Default::default()` 即为原速。向 `MediaCommand::Rate` 传入经过校验的 `ContentRate`。可用 `ContentRate::try_from(speed)` 校验并转换数值。倍速上下限常量 `MIN` 和 `MAX` 已从 `AudioRate` 移至 `ContentRate`。
- 原生播放器通过 `MediaBackend::play_video` 统一接收影片及其音轨，已移除单独提交音轨的 `MediaPlayer::play_video_audio`。自行管理音频服务的宿主仍可调用 `AudioActivityService::play_video_audio`。
- 原生 `VideoPlayback::start` 和 `start_with_decoder` 接受 `FnOnce` 源取消回调。首次停止、取消或销毁播放实例时调用一次。迟到的解码结果无法重启播放。
- 媒体后端用 `retire(id, reason)` 替代 `cancel(id)`，返回最终位置和 `MediaRetirement` 指定的结果。视频的 `retire` 与 `take_result` 都通过 `MediaCompletion::video` 移交最后的视频请求，音频将该字段留空。
- 在 `stop` 后调用 `AudioOutput::poll_close`，在 `close` 后调用 `MediaBackend::poll_cleanup`，分别替代原先的 `close_complete` 和 `cleanup_pending`。每次调用推进一轮清理，完成时返回 `Ok(true)`，仍需等待时返回 `Ok(false)`，失败时返回 `Err`。Vita 音频端口释放失败时会重试一次，再次失败会向宿主报告错误。

## 0.4.20 — 2026-12-23

### 播放器与 Aside 脚本

- 读档时，主任务在 `run_flow` 前直接等待尚未完成的画面呈现、截图或焦点变更，不再导致读档卡住。脚本可以在 `await` 处捕获错误。若未捕获，读档会中止，原会话继续运行。
- 存档捕获失败或被输入打断时，动画和计时器不再突然快进。捕获期间挂起游戏，恢复后也不会重复扣除暂停时间。
- 场景更新后，即使上一帧重新加载图片像素失败，播放器也会重绘新画面。
- 脚本等待后台读取资源时，静止画面可以休眠。即使播放器的其他模块先处理了后台通知，发起读取的脚本也能收到结果。
- 修复了 WGPU 截图可能漏掉两个效果之间的绘制内容，或在效果与其他图层一起批量绘制时崩溃的问题。
- WGPU 批量绘制效果时，使用独立源纹理的效果也会按计划裁剪源图。此前申请整张纹理可能超出离屏内存预算，导致这一帧无法绘制。
- `page_stack.with(...)` 和 `tab_bar.with(...)` 现在可以像其他舞台节点一样，一次更新选中值和布局属性。
- 编译器现在会检查 `video.play(...)` 和 `scroll.reveal_child(...)` 的 `owner` 参数，与对应函数保持一致。可传入节点、作用域或 `null`。

### Rust 集成与迁移

- `StoryRuntime::driver_mut()` 现在返回 `Option`。存档捕获时返回 `None`，捕获会继续。如需立即交付输入，请调用 `driver_mut_interrupting_capture()`。
- 宿主领取存档或截图请求后只能交付一次结果。即使 VM 还在还原数据，重复交付也会返回 `false`。`capture_pending` 现在表示宿主是否仍可交付该结果。
- 只需调用一次 `AsideSessionUi::with_media_for_all_sessions(factory)`，首次启动、新开游戏和读档时都会创建独立的媒体后端。`StoryRuntime::set_media_factory` 和 `with_media_factory` 仍只影响后续会话。
- 自定义资源加载器可用 `AssetLoader::needs_poll` 表示本地还有待处理的工作，也可继续显式唤醒宿主。
- 原来实现 `LogicalReferences` 的宿主，保存时改用 `CaptureReferences`，恢复时改用 `RestoreReferences`。`TypedRestore::step` 现在接收适配器的可变引用。`capture_field`、`connect` 和 `finish` 还会收到对象的 `&LogicalReference`。存档格式不变。
- 分段撤销或重做文本时，现在会遵守 `NativeBudget::Exact` 的预算上限。编辑操作无法继续时，`NativeDispatch::BudgetYield` 会报告下一步所需的最低工作量。请通过 `SessionVm::step` 继续执行，并使用它返回的票据。该票据可能与上次相同。
- 调用 `heap.property_batch_required_work(plan)` 时去掉第二个参数。准备和提交时仍需传入原始写入项。每次调用 `PropertyRead::read` 都计入校验预算。提交单字段批次前，校验器会重新检查从其他宿主对象读取的值。
- 更换或解除属性绑定时，若绑定版本号耗尽，或断开派生值的依赖所需的内存不足，原订阅会保留。批次准备完成后，若新增的 `require_writable_property` 写回要求与只读源冲突，VM 会重新准备该批次。
- 可通过 `DeliveryId::task()` 查询哪个任务返回了结果或抛出了错误。读取或领取结果时，VM 仍会检查它是否有效。
- `VerifiedProgram::native_function` 可查询原生注册项对应的第一个可调用函数，无需遍历函数表。
- `StandardLibrary::dispatch` 现在只读借用处理器表，运行同一份已链接程序的多个 VM 可以共用它。
- 编辑器集成可用 `source::api_for_target` 选择构建目标，语义绑定不完整时可用 `BuiltinCatalog::completion_members` 查询补全建议。
- 请把已移除的 `OutputTail::supports_coverage` 改为 `EffectShaderDescriptor::supports_coverage`。着色器描述还提供 `matches_program_layout` 和 `checked_payload_len`，已有着色器文件的格式不变。
- 可用 `StaticSoundQueue::segment_storage_bytes` 计算音频队列的片段条目占用，与 PCM 分开计费。
- 读取 `distribution::Exported.kind` 可判断输出布局。直接构造或完整解构 `Exported` 时需包含 `kind`。命令行的 JSON 输出保持不变。

## 0.4.19 — 2026-12-15

- 新增 `text_fit: "wrap_shrink"`。先按原字号换行，仍然放不下时才整体缩小。富文本和注音一起缩放，逐字显示期间字号和断行固定。`none` 和 `shrink` 的行为保持不变。对 `TextFit` 做穷举匹配的 Rust 宿主需补上 `WrapShrink` 分支。
- 移除实验性 Cargo 特性 `reel-render/gxm-tile-destination` 及其查询方法 `current_pixel_blending_for_profiling`。自定义构建如启用过该特性，请移除对应参数。标准 Vita 播放器的混色模式和 sRGB 输出保持不变。

## 0.4.18 — 2026-12-14

- 修复多路音频或多段循环同时播放时，部分历史记录无法跳转的问题。剧情状态较大时，记录每句对白的回退点也更快。
- 降低资源索引的常驻内存占用，包含大量小文件的游戏受益更明显。RPK 资源卷格式不变。
- 降低长列表更新、大场景中局部控件动画和文字重绘的开销。空控件不再保留闲置的绘制缓冲区。
- WGPU 渲染器在启动时一并准备内置背景混色管线，避免场景首次使用混色时临时编译造成停顿。
- 修复 Aside 嵌套代码块在末尾没有分号时丢失返回值的问题。
- 修复在 Aside 的 `flow` 中创建本地类或导入类的实例时触发类型错误的问题。
- 修复校验字节码时将编译器内存超限误报为字节码错误的问题。Rust 宿主构造 `bytecode::Error` 时可使用 `Error::new(kind, detail)`，或在结构体中填写新增的 `allocation_limit_exceeded` 字段。

## 0.4.17 — 2026-12-13

- Android 可直接读取 APK 或首次启动时选定的文件夹，覆盖安装后清理旧版解出的游戏数据并保留存档。
- Android 默认导出单个 APK，打包内容超过 2 GB 时自动分离出 `data/` 文件夹。将 `[android].delivery` 设为 `"external"` 可在更新脚本时复用原资源卷，设为 `"apk"` 则要求打成单个 APK。
- 设置 `[android].delivery = "play"` 和 `BUNDLETOOL_JAR` 即可导出 Android App Bundle，资源通过 Play Asset Delivery 随应用安装。
- 修复部分 Android 设备因着色器参数缓冲区上限较低或渲染表面继承窗口透明度设置而无法启动的问题。
- 修复窗口在字体加载期间获得焦点时，游戏可能停在第一句对白的问题。
- Android 发布版播放器移除本地符号并压缩重定位表，减小安装包体积。
- 源码构建更新到 Rust 1.100.1、WGPU 31、`vita-native` 0.1.0 和 `wasm-bindgen-cli` 0.2.130。自行编译 Vita 播放器前请更新 nightly 工具链和 `rust-src`。

## 0.4.16 — 2026-12-13

- 请使用同一版本的命令行工具和播放器，重新编译 ASB。ASB 文件格式仍为版本 1，部分原生接口签名已更新。使用位置参数时，`image`、`video` 及其 `with` 方法将 `warp` 和 `warp_weight` 放在布局参数之前，`layered_image` 依次接收图层、调色和布局参数，`tween` 最后接收 `from`。使用具名参数的调用无需改写。
- 大型脚本加载更快，开始剧情时占用的内存更少。桌面渲染器在启动时准备常用转场，按场景需要创建遮罩渲染管线。
- 无限循环的视觉动画按设定帧率采样，切换片段时不再额外插入一帧。
- 脚本再次等待时钟信号时，即使上一帧还在绘制，也能按时唤醒。
- 即使一帧内有大量属性变化，虚拟列表也会等共享姿态的立绘更新后再提交画面。
- 向已读台词追加未读内容后，存档会保留整句更新后的阅读状态。
- 新对话或选项提交失败时，不再意外关闭快进。
- 重新显示经过 `repack` 处理的图片，或切换到同一图集的其他区域时，会复用仍在显存中的纹理，避免频繁切换表情时重复上传同一张图。
- 分层图片会应用图层属性绑定中的缩放和偏移。读档时，即使先保存了绑定目标，再保存数据源，也会恢复模型和 State 字段之间的绑定。
- 更新图片时，如果 `warp` 与四角映射、九切或平铺冲突，更新会在生效前被拒绝。可以在同一次 `.with()` 调用中切换模式。
- `emit` 新增可选的 `opacity_curve`，可让每个粒子独立淡入、停留、淡出。
- 用 `blend_pose` 混合姿态，用 `spring` 让头发和衣饰跟随动作回弹。只读绑定 `bind(value, scale: ..., offset: ...)` 可以缩放或平移共享数值。存档会保留混合状态、跟随速度和播放顺序。
- 用 `Playback.level()` 读取当前音频峰值，按语音驱动动画。静音、暂停或不支持采样时返回零。
- 长关键帧轨道会直接定位到当前片段。立绘网格只为可能出现在画面内的行预留临时空间。
- 新增 `stage.frame_sample()`，可按逻辑时间统计已接受的帧数。即使脚本没有等待画面呈现也能计数，采样不会触发额外绘制。
- 新增 `motion` 和 `keyframes`，通过共享模型驱动立绘的多个图层。图片可混合最多八组具名位移，使用 `warp_field` 一次生成每组网格数据。新增 `spring_out` 回弹和 `step_end` 阶跃缓动。逻辑存档支持模型字段绑定和动作轨道。
- 图片支持规则形变网格 `warp`，可使用 `tween` 控制带方向的形变权重 `warp_weight`。桌面和 Vita 使用相同的几何与纹理坐标。
- `layered_image` 构造器和返回的 `LayeredImageNode` 支持统一设置饱和度、亮度和颜色偏移（`saturation`、`brightness`、`color_offset`）。每个图层继承未单独指定的属性。

## 0.4.15 — 2026-12-12

- 用 `reel export --release -t web` 生成静态网页游戏，用 `reel serve` 在本机试玩。WebGPU 播放器支持分卷、翻译、触控和浏览器存档。
- Web 游戏总容量可以超过 256 MiB。播放器按需下载资源，自动预取后续图片，再次打开时复用缓存。音频和舞台视频由浏览器流式解码。旧版 Web 工程需重新导出，部署时上传整个目录并开启 HTTP 字节范围请求。
- 用 `reel export --release -t android` 生成未签名的原生 APK。工具包自带 ARM64 播放器，支持触控、前后台切换和应用私有存档。导出需要 JDK 和 Android SDK，安装前请签名。
- `reel init` 创建一个带分支选项、字体和字体许可证的可玩项目。已有文件不会被覆盖。
- `reel check` 与 `reel dev` 支持相同的项目目录和 `--entry`。可以在启动播放器前单独检查某一章。检查成功时，`--format json` 输出的 `story_entry` 标明所选入口。
- 构建、导出和清理时，终端会尽量显示相对于当前目录的路径。`reel clean` 会正确指出项目查找或文件操作失败的原因。
- 临时页面可用 `stage.show` 打开。构建函数返回一个未挂载的节点，调用 `page.finish(value)` 关闭页面并交回结果。需要自行控制挂载和等待时，仍可使用 `scope`。
- 命名参数拼错时，诊断会标出参数名。只有一个明确候选且该参数尚未传入时，编辑器可一键更正。参数类型错误会标出传入的值。
- 在多行数组的最后一项后保留逗号，格式化时就会让每项独占一行。
- `image_skin` 各状态和 `audio.queue` 中直接写出的路径找不到资源时，`reel check` 和编辑器会给出警告。编辑器也能补全这些路径。
- `saves.copy` 在替换目标存档前校验源存档的压缩数据。数据截断、校验失败或解压后超出预算时，原备份保持不变。
- 修复整体替换文本后继续输入或删除时使用旧选区的问题。输入法组合区间失效或端点落在 UTF-8 字符内部时，文本控件会安全地结束组合。
- Web 预览能正确处理输入法组合期间松开的按键。辅助触点移出画布或失去捕获时，不再打断主触点操作。
- 按目录名的实际大小写补全资源路径。编辑器、预览和打包共用平台覆盖目录的查找规则。
- 编译检查和编辑器提示保留宿主函数声明的 `Bytes` 参数与返回类型。
- Rust 的 `reel_storage::publish` 支持直接传入当前目录下的文件名。路径缺少文件名时返回 `InvalidInput`。
- 自定义音频后端调用 `Renderer::process` 时，不足一帧的尾部样本会静音，播放位置只按完整帧推进。

## 0.4.13 — 2026-12-02

- 读档时保留已结束视频的播放句柄类型。
- 试玩和转换规则查询按区分大小写的文件名查找素材。收到素材变动通知后刷新编辑器警告。
- 复用每个模块第一次解析的结果，缩短项目冷编译时间。
- 缩短只生成着色器或按精确路径配置素材转换的项目的试玩启动时间。
- `audio.group_volume(group)` 可读取音频组上次设定的目标音量，`random().float_range(min, max)` 可从指定数值区间抽样。
- 新增 `wait(seconds)` 简化计时动作，播放句柄可直接调用 `volume`、`stop(fade:)` 等音频控制。多行对白可指定共用语音和头像。
- 闭包可直接返回非空对象字面量。`min`、`max`、`clamp` 和 `PI` 无需导入即可使用。`rich_concat` 可拼接普通字符串和富文本。
- 新增脚本控制台日志，`reel dev` 支持指定预览入口。
- 可用 `reel dev PROJECT_DIR` 从别的目录预览项目，用 `reel fmt FILE` 格式化单个文件，并用 `-t` 或 `--target` 选择资源目标。
- `reel prepare-resources --explain PATH` 可查询资源选中了哪个源文件、命中了哪条转换规则。
- `reel check` 提示找不到的字面资源路径，并报告 `distribution.toml` 中未知的平台段落。
- 读档后恢复历史记录中的语音、头像和自定义备注。
- 修复历史界面读取头像和备注字段时的类型错误。
- 降低大型游戏包的内存占用，脚本调用原生接口时遇到内存超限可捕获资源错误。
- Vita 游戏可在 `distribution.toml` 中用 `[vita].script_memory_mib` 申请剧本内存上限。
- F11 控件选取和 F12 绘制调试只在调试构建中启用。

## 0.4.12 — 2026-12-02

- 新增 `assets.prefetch` 与 `scope.prefetch` 显式预读提示接口，供剧情、数据驱动演出及 2D 小游戏按需声明预读资源，随作用域自动清理并在快进期间暂停。
- 剧情等待点与页面工厂使用紧凑的图片预读提示，按项目目标平台的资源检查路径，并在切场时短暂保留已解码的图片。
- 历史记录支持头像和同一句对白的多条语音，可由当前 Reading 统一回放。
- 支持在追加对白时附带语音，或用 `Speech.note_history` 给现有历史条目附加自定义回放数据。
- 存档标题等信息超出大小上限时拒绝保存，避免覆盖现有存档。

## 0.4.11 — 2026-12-01

- 复用指令检查结果和存档恢复的调用目标，缩短游戏启动时间。

## 0.4.10 — 2026-11-30

- Vita 为通过画质检查的不透明纹理选用原生 YUV422，并改进 BC 压缩块拟合及 P8 调色板选择。
- 移除 YCoCg BC3 及其上传解码。请重新导出 Vita 游戏数据，并与匹配的播放器一起发行。
- RPK 发行包默认使用 LZ4HC 9，沿用现有归档格式。
- Vita 的普通舞台图片可按需启用 RGBA8 无损重排。

## 0.4.9 — 2026-11-29

- 新增 `Node.reparent`，转移已挂载的子树时保留节点拥有的活动和媒体，不重新启动；原有 `add` 和同父节点 `move` 的契约保持不变。
- 恢复时钟时替换过期的活动截止时间，并保留当前 Root 在恢复期间发出的暂停与继续命令。
- 逻辑存档捕获使用本轮主线程剩余时间，减少每个工作分块后的无谓让出。
- 新增只读的 `reel-dev save-inspect`，无需执行剧情即可统计已提交的逻辑存档和选定的原生资源引用。
- 纹理 `auto` 与未量化原图比较，按显示误差细化 BC 压缩块，检查暗部渐变、局部坏块及过滤后的透明边缘，并比较 sRGB 和 YCoCg BC3 等方案的画质与实际包体收益。YCoCg 只在上传时进行一次 GPU 解码；Vita 绘制流通过 sRGB 写回和 half4 混合保留暗部层次。高精度后备格式在同一门槛内减少多余的 RGB 精度。使用新格式的资源需要更新后的播放器；显式 8 位规则保留原来的精度策略。
- 输入反馈阶段等待派生属性稳定后再更新舞台，确保文字与显示范围在同一批次内更新。
- `reel-dev package-size` 报告各模块的最大寄存器数及最大的函数帧；这些静态计数不代表运行时内存占用。

## 0.4.8 — 2026-11-29

- 为新增节点属性更新节点构造器、`list`、`view` 和 `layered_image` 的原生 ABI。游戏 ASB 需要为此运行时重新导出，ASB 文件格式仍为版本 1。
- `reel-dev package-size` 可选统计已导出资源的索引开销，分别报告主机预算占用和经校准的 Vita32 容量估算。
- 音频新增可等待的 `Playback.started()`，支持暂停期间准备资源、启动前的终止结果和逻辑存档恢复。
- 新增 `reel-dev package-size`，无需启动游戏即可统计 ASB 的字节码容量与各模块大小。
- 节点通过 `feedback_alpha` 和 `feedback_paused` 控制残影。残影按原位叠加，在应用组透明度、遮罩和混合之前合成，由原生 60 Hz 时钟驱动，读档后从当前画面重新积累。
- 转场、截图和缩略图保留对应帧的残影结果，所用存储单独计入预算。
- 文字和控件标题支持 `reveal_fades`，最多为 32 段 UTF-8 范围分别设置渐显，共用一次文字排版。继续支持现有的绑定、补间、硬截断、注音和读档行为。

## 0.4.7 — 2026-11-29

- 跨函数共享重复的不可变字节码描述数据，减少大型游戏的启动和运行内存占用。
- 回收模型表已删除字段的元数据，反复增删历史附属数据时，存储与删除开销保持有界。
- 通过 `game.configure(history_limit: ..., history_bytes: ...)` 配置历史保留量，每个阅读上下文默认保留最近 200 行与 1 MiB 数据，释放更早的可观察条目，读档应用当前设置。
- 为历史选项更新 `game.configure` 原生接口 ABI。游戏 ASB 需要为此运行时重新编译，文件格式版本继续保持 1。
- 剧情存档保留富文本，读档后可带着原排版继续对白。

## 0.4.6 — 2026-11-28

- 逐段读取磁盘上的 ASB，降低启动时的内存占用。
- 载入大型剧本时复用续接校验结果，省去无关的指令扫描。
- 为 Vita 大型作品在已加载代码之外保留 VM 工作空间，实际分配由进程内存账本管理。
- Vita 自动转换纹理、分块图和图集时，紧凑格式超过画质误差门槛就换用更高精度的格式。
- Vita 使用圆圈确认、叉返回。自定义操作可用 `GamepadConfirm` 和 `GamepadBack` 跟随平台键位。
- 将 Vita 运行错误记录到游戏数据目录内的 `last-error.log`。
- Vita 当前场景资源可以借用归档索引的剩余额度。常驻额度用尽时，日志会给出预算和物理内存占用。
- 记录 Vita MAIN 和 CDRAM 的采样峰值，发行验证可以按项目设定的限额检查。
- Vita 在场景更换时回收不再使用的纹理，为长时间游玩时的新资源读取留出 MAIN 内存。
- Vita 按设备时区显示存档时间，存档继续保存 UTC Unix 时间戳。
- 将 Vita 原生依赖更新到包含 RGB8 和 P8 纹理支持的主分支提交。

## 0.4.5 — 2026-11-22

- 在浏览器预览中准备和加载自定义 WGSL 效果。
- 浏览器编辑器复用 Reel 语言服务，提供补全、悬停说明和诊断。
- CLI 使用 Skera 裁剪 TrueType 和 OpenType 字体，支持共享轮廓的字体集合。
- 移除舞台节点时，清除仍存在的绑定中的瞬时交互状态。
- 浏览器预览内容按鼠标滚轮方向滚动。
- 通过 `reel-web` 在支持 WebGPU 的网页中嵌入 Aside 源码预览。它用 Reel 编译器编译代码，报告诊断范围，并在浏览器画布上运行共用播放器。
- 网页获得焦点后开始显示预览对白，包括键盘焦点仍在编辑器内的情况。
- 将创作指南移至 Reel 官网。引擎仓库保留实现文档和可执行的编译器测试用例。
- 通过 `reel export --release --runtime <player>` 使用从源码构建的播放器。需要附带文件的平台仍可使用播放器目录。
- 将每个 Vita 游戏导出为独立 VPK 和数据目录。在 `distribution.toml` 设置 LiveArea 标题，将资源、存档及设置放在 `ux0:/data/reel/games/<TITLE_ID>/`。从 LiveArea 直接启动游戏，移除共用 Vita 启动器。
- 在 `distribution.toml` 设置桌面标题、应用 ID 和可选 PNG 图标。将图标嵌入 Windows 可执行文件，生成 macOS 应用包，并注册 Linux 应用菜单入口。配置发行标识后，存档及设置放在用户的应用数据目录。
- 编辑器展示 Markdown 和易读的签名。具名参数补全提供参数说明和可选值。
- 在公开 API 参考中补充 `bind`、`value_of`、对白、富文本、视频来源及播放请求的说明。
- 对已知普通结果上多写的 `await` 给出诊断，并提供移除操作。
- 用 `sequence(...)` 和 `parallel(...)` 组合动作。将 `a.then(b)` 改为 `sequence(a, b)`，将 `a.together(b)` 改为 `parallel(a, b)`，然后重新导出受影响的游戏。
- 用 `repeat(action, times: ...)` 重复动作，以 `action.run(...)` 启动，并通过活动的方法控制运行状态。活动由作用域持有时，将作用域传给 `owner`。
- 通过 `node.play(...)` 播放视频。音视频播放句柄共用 `seek`、`at` 和 `position`。
- 表类型标注使用 `table`，按需从 `reel` 或 `std` 直接导入。移除 `Map`、`reel::prelude` 和 `std::prelude` 源码别名。

## 0.4.4 — 2026-11-22

- 后台存储任务完成后唤醒等待中的剧情。捕获、恢复和发布结果仍按主线程工作额度推进。
- 新来源的纯文本或标记内容相同时，复用文字投影。
- 通过导入和转导出的辅助函数及穷尽匹配分析受限副作用。在 CLI 和编辑器诊断中定位到原始操作。
- 用 `field?: Type` 声明可选记录字段，用 `array<Type>` 声明带元素合同的数组。逻辑存档保留带类型的数组及其别名关系。
- 对白支持 `voice` 和 `voice_volume`。历史保留语音路径供重播，读档随场景恢复仍在播放的对白语音。
- 增加 `audio.duck`，由播放句柄持有临时增益。语音以外的播放请求不接受 `skip: "omit"`。
- 普通拟合图片支持四角几何。四边形沿用现有纹理采样和舞台变换。
- 使用本播放器时重新导出游戏包。ASB 和逻辑存档保持格式版本 1。

## 0.4.3 — 2026-11-22

- 支持模块级 `type` 别名。导入与编辑器导航使用同一份声明。
- 字符串增加字面子串 `contains` 和 `find`。`find` 返回从零开始的 Unicode 标量索引，可传给 `slice_scalars`。
- 数组和元组增加 `all`、`index_where`、`count`、`map` 和 `filter`。回调按集合顺序在 VM 工作额度内运行。
- 用 `for index, item in items` 同时绑定从零开始的索引和元素，无需复制序列。
- 使用 `..` 匹配记录的部分字段，用 `if let` 绑定匹配成功的结果。
- 诊断经分支和具名辅助函数证明的禁止副作用，并诊断已推断不可等待的调用结果上的 `await`。
- 语音播放可用 `skip: "omit"`，在快进期间省掉读取及解码。使用 `audio.play` 的项目须按更新后的原生签名重新导出。
- 桌面与 Vita 的着色器 `clamp` 均接受动态边界，采用明确的 min/max 语义。
- 从已有存储整形普通标签文本。Ruby 布局保留位置映射，整形后释放临时文本缓冲。
- 舞台节点退休时批量清理订阅和引用，跳过未绑定属性及已退休节点的交互更新。
- 性能报告分别记录几何传输和计时的几何通道。桌面跟踪记录剧情唤醒来源及虚拟列表准备和节点退休耗时。

## 0.4.2 — 2026-11-22

- 追踪具名辅助函数转发的任务启动和派生计算中的宿主调用，诊断被禁止的操作。编辑器可同时显示辅助函数调用与原生操作。
- 支持具名变体、可选载荷、穷尽匹配及编辑器支持的枚举。`match` 同时接受固定元组和记录模式。
- 根据已声明的 Root 推断持久类和默认 key，解构带类型的 context 记录时保留等待值类型。
- 剧情活动和转场可用 `skip: "finish"` 在快进时直接完成。按更新后的原生签名重新导出项目。
- 可跳过且等待推进的对白在首次发布投影前补全文字，推进依然等待该帧被接受。
- 常见 JPEG 图像直接解码到最终 RGBA8 缓冲。
- 桌面初始化颜色转换表时减少标量转换，保留相同半精度数值。
- 文件头提供所需分配大小时，静态无损及扩展 WebP 直接进入有界解码器。
- 性能工具报告采集可跳转历史位置的开销。
- 相机为平行平面提供深度，绘制和输入几何共用投影变换。
- UTF-8 字符串增加 `strip_prefix`、`strip_suffix`，支持分片执行和编辑器签名。
- Aside 与绘制函数共用 `clamp`、`mix`、`smoothstep` 和 `modulo`。格式化时保持简短的有返回值条件式紧凑。

## 0.4.1 — 2026-11-21

- 已声明的 flow 可自动生成对白检查点，无需在项目其他位置先声明 `point`。新发现的等待可改变相关 flow 中生成的 point key，显式 point key 保持原名。
- Vita 准备资源时检查可识别的 MP4 容器和轨道元数据，并将视频转换限制在 960×544。
- 桌面性能报告加入选定的唤醒截止时间、实际唤醒原因和轮询取得的渲染完成记录。
- 双语创作指南补充作用域退出与相机组合。
- 下一时间片就绪后立即继续读档恢复。
- 目标未变时跳过重复的动画检查。序列只有一个已调度步骤时直接对该步骤采样。
- 每个解码线程有足够工作区时，让更多桌面 PNG 并行解码。
- 将已整形字形拆成不同绘制样式时只遍历一次。
- 帧验证、图片规划、字形及效果共用一次资源句柄查找。
- 将资源 IO 和解码的完成结果直接交给所属请求。
- 数字匹配模式直接和字节码常量比较，省去临时寄存器。
- 聚焦标签及等待页面栈选择时，通过现有资源队列准备已知图片，包括在布局数据中按固定索引选中的图片。
- 准备布局用的图片固有尺寸时，复用已经开始的定尺寸图片工作。
- 通过现有所有权数组追加舞台子节点，省去每次重建整个列表。
- 建立图片预测时跳过无法挂起的调用。带类型参数的发现工作额度用尽后继续分析续接位置。
- 通过已证明的方法分派和只读目录查找预测图片。对白预测优先于无关舞台预取。
- 桌面和 Vita 在纹理驻留时保留可复用的图像来源，分别计量解码图像和来源元数据。
- 复用 PNG 行缓冲，数据块之间只复制解压滑动窗口。
- 批量清理已释放的资源记录。
- 切页和切场景时复用近期解码的图片像素，并在可见资源需要空间时立即回收。
- 还原 PNG 行后省去向第二个滤波缓冲逐行复制。
- 剧情等待时预测从模块只读目录选择的图片路径。
- 一起准备已配置字体，定尺寸场景图片请求可先于外观资源完成开始。
- 桌面有空闲线程和工作区时，并行解压和还原大型 PNG 像素行。
- 增加 raster 导出规则，在资源归档中保存精确的 RGBA8 解码像素。播放器可直接加载。
- 读档时按原资源版本复用仍存活的纹理。
- 批量扫描图片开头的不透明行并一次记录覆盖范围。
- 相邻字形复用当前图集页，只为已记录几何保留字形租约。
- Aside VM 读取宿主属性时只解析一次宿主。

## 0.4.0-dev.3 — 2026-11-20

- 索引纹理的调色板完全不透明时跳过像素扫描。计算图片覆盖范围时一并检查 BC3 透明度选择值。
- 每个可见纹素只量化一次，存储填充区复制边缘值。
- 两个渲染器在缓存的文字段之间共用字体和字形查找状态。
- 每次读取被观察的 Aside 属性时只解析一次来源。
- 不影响预期观感且能节省驻留空间时，Vita 单层纹理选用原生 P8 或 RGB888。半透明素材和 mip 链可用 RGBA8。
- 按导出目标选择发行播放器。Vita 默认导出共用启动器的数据包，跨系统桌面导出要求提供播放器目录或仅输出数据。
- GXM 纹理布局使用独立于桌面的转换缓存。MP4 在归档中连续存放，可直接定位。
- 在导出时细化难以压缩的 BC3 透明度块。纹理、瓦片和图集页超出 BC 误差门槛时，`fallback = "rgba8"` 保留缩放后的可上传像素。`convert = "copy"` 随包分发原文件。
- 移除 BC-Crunch 解码。用过该编码的预发行纹理资源须重新导出。
- Vita 单层 RGBA8 纹理默认只对齐行宽，可显式要求二次幂填充。
- 在有限动画和延时等待期间准备已知的后续图片。
- 简单有损 WebP 可直接进入有界解码队列。
- VM 批量处理普通标量默认值，一次构建舞台属性表。
- 新桌面纹理原本就需要分段上传时，跳过两端的透明行。
- 增加桌面资源转换 `qoi`，加速选定 8 位图片的无损解码。
- 文件头提供布局所需的尺寸后，即可准备可见的定尺寸图片。
- 先用桌面已映射上传缓冲的剩余空间处理栅格与预制纹理行，再为剩余部分分配空间。
- 将大面积透明图片上传至新桌面纹理时，跳过两端透明行。
- 原生参数准备留在同一 VM 帧，直到工作额度或截止时间需要让出。
- 桌面先取得帧提交槽位，再准备字形和绘制资源。
- 在已验证的 Aside 字节码中索引连续的短字面字符串测试。
- 有界 PNG 解码工作区与驻留像素缓冲分别计量。
- 单次提交的多个栅格行范围复用已映射上传缓冲，单独报告暂存分配。
- 有界非交错 RGB8 PNG 逐行直接解码到驻留 RGBA 缓冲。
- VM 的普通表写入跳过模型和属性观察者记录。
- 字形准备以深度计数器跟踪普通裁剪，只为需要的作用域分配工作栈。
- 导出时累加归档输出位置，每个压缩块目录批量写入一次。
- 桌面在顶点和索引数量小幅变化时复用几何缓冲。
- 绘制顺序变化时按来源和命令索引已记录几何。
- 直接借用普通舞台构造参数，直到属性绑定改变其值。
- 最终图像解码结束即释放编码输入。
- 每批未缓存的字形共用字体缩放配置。
- VM 使不可达句柄失效时检查已脱离舞台的组件能否回收。
- 每通道最多 8 位且附加数据有界的 PNG 可直接进入解码，支持调色板及透明色键。
- 编码时复用已验证的字节码大小，写入调试源码时只压缩一次。
- 翻译、效果和遮罩编译共用目标分支选择。
- 同批桌面栅格图片上传分配到同一个暂存缓冲的空闲区间。
- 共用 IO 线程读取资源载荷时，播放器能继续访问归档元数据。
- 将视觉资源准备计划编译到 ASB，使对白和转场无需在播放时遍历字节码即可准备已知图片。
- 公开实测滚动上限 `max_scroll_x` 和 `max_scroll_y`，便于定制导航和滚动条可见性。
- 执行指令或分配默认参数时复用已通过准入的字面量查找。
- 大型字符串匹配中的短模式使用 VM 的直接字面量检查。
- 所有已准备和已提交的读取者释放桌面转场纹理后，将其归还临时池。
- 按排队帧的时间戳安排媒体更新，使更新更接近画面应出现的时刻。
- 桌面上传图片时跳过解码图非零透明范围以外的颜色转换。
- 桌面多重采样渲染时，为大型裁剪组复用空闲的视口纹理。
- 场景需要图片时，将现有图片及共用图集请求升为可见优先级，包括已经开始的读取。
- 同一游戏重开或读档时复用近期上传的图片，无需在 CPU 另留一份像素。
- 挂载索引可直接提供长度和版本时立即加载打包资源，省去单独的元数据请求。
- 桌面事件循环等待与帧准备、GPU 提交分别记录。
- 多重采样临时目标使用更宽的容量档，减少动画范围变化时的桌面离屏分配。目标原有某个轴能放入视口时，该轴的填充留在视口内。
- 跨帧复用稳定图片、字形图集页和纯色填充的桌面绘制绑定。
- 桌面播放器根据窗口物理像素尺寸设置初始纹理上传缓冲。更大的图片仍按需分配。
- GPU 结束读取后，桌面图片暂存缓冲可复用于视频上传。
- 移除节点的 `preload` 属性。播放器使用空余加载容量，在已保留的模态页隐藏时准备其将显示的图层。
- 对白等待期间可准备下一张图片或字面量描述的多层图片，包含由辅助函数转发或按已知表情名选出的描述。滚动、控件和对白共用空余图片预算。带遮罩的转场也会在旧画面还能看到时开始准备遮罩。
- `layered_image` 接受图片描述数组。整个组合、单层和独立属性均可普通绑定。原先传回调的脚本可用 `derive` 包装。
- `image_skin` 与 `appearance` 通过 `highlight` 共用指针和导航素材。皮肤状态可用基础图的裁剪元组。播放器用空余加载容量准备可见皮肤的其他文件。
- 散文件播放每个会话只探测一次可用的平台目录。只有公共素材的游戏直接打开各文件。性能报告分开记录来源定位和载荷读取，并统计散文件打开及查询元数据的次数。
- 使用资源转换规则的项目播放时使用内存资源索引，启动省去重写发行索引和重复查询未改文件的大小。

## 0.3.15 — 2026-11-18

### 变更

- Windows 上，新游戏及读档在游戏线程之外准备替换音频流。播放器先释放上一混音器，再把音频端点交给新会话。
- 桌面在现有内存预算内可同时解码至多三张独立 RGBA8 PNG。带元数据的 PNG 保留完整解码额度。
- 在隐藏子树加载后续图片时保持可见布局。节点移动后复用仍在加载的图片请求。
- ASB 写入和载入复用已验证的字节码摘要。
- 构建压缩翻译前查找可复用的已有翻译归档。
- 桌面存档与构建直接发布已同步的暂存文件，每次写入省去一次重命名。
- Aside 遍历数组、元组和整数范围时复用迭代器及其来源。
- UI 帧准备对固定大小的绘制命令跳过载荷复制。遮挡规划在进入作用域时才分配裁剪和隔离栈。
- 音频解码跨数据包复用缓冲额度。将预留调整为原有大小时省去资源预算锁。
- Aside 语法缓存增长时复用子树哈希。编辑器链接复用已解析模块，编译器每次构建只索引一次原生声明。
- 更新单个舞台节点省去临时堆缓冲。图片请求复用舞台索引，判定定尺寸图片是否需要视口布局。
- 音轨只混合并清理每个输出块实际消费的暂存样本。

### 修复

- 项目根模块 `src/mod.aside` 支持诊断和定义跳转。
- 同一字体或效果着色器的并发请求可共用一份驻留资源。
- 用当前视口判断失败的图片瓦片是否阻止帧呈现。
- 剧情编辑删除存档行原有的活跃局部值后仍可读档。若新版用另一类等待替换保存时的对白，读档报告不兼容的 point。
- 检查点恢复拒绝无效数据后释放临时 VM 根。

## 0.3.14 — 2026-11-18

### 变更

- 构建和导出直接从编译程序和已准备的资源清单组装最终 ASB。

### 修复

- 手柄输入和后台工作可唤醒桌面播放器，未变的场景无需重绘。
- 会话清理结束后立即退出桌面播放器，即使还有待触发的唤醒期限。
- Aside 分组导入中的模块分隔符之后可补全公开导出项。
- 编译后的游戏使用旧宿主签名时，诊断给出原生函数及缺失参数。

## 0.3.13 — 2026-11-17

### 新增

- 在桌面开发会话复现问题时采集帧耗时和源码诊断。
- 用指定场景、提交间隔和内存限制验收目标导出及完整播放记录。

### 变更

- 桌面的纯色和渐变绘制跨帧复用一张画刷纹理。

### 修复

- 桌面在导出时拒绝不支持的 MP4 音轨。
- 原生控件动画跟随呈现节奏，脚本时钟保持各自期限。
- 回收未使用 VM 对象后重试读档。容量仍不足时报告错误并保留运行中的会话。
- GPU 释放共用桌面画刷纹理且其他资源需要空间时，将其归还渲染预算。
- 启动播放前检查性能策略，将帧测量关联到原始请求。
- Windows 切换会话时清空已排队的音频，复用已协商的设备格式。
- Windows 路径写法与文件系统不一致时，也能从未保存编辑文档解析导入。

## 0.3.12 — 2026-11-17

### 变更

- 标记叶子 VM 对象时不入队，借一次堆查询扫描相邻引用。
- 文字换行超宽时，相同宽度仍可复用测量结果。
- 上传有透明度的桌面纹理时，每块只转换一次相同来源像素。
- 性能采集分别报告整形、换行和绘制边界索引。
- 注册资源时按四个像素一组扫描透明度和不透明范围。
- 填充字形栅格化复用已缩放的轮廓边界。
- 重绘迟到时，原生控件动画保持固定采样节奏。

## 0.3.11 — 2026-11-17

### 变更

- 分块连续扫描 VM 帧根，每个 GC 时间片只查找一次对应寄存器窗口。
- GC 直接释放不可达的 VM 值块。
- 按需分配音频片段队列，未排队的声音不占队列存储。
- 桌面首次配置复用音频设备探测结果，避免恢复时再次枚举格式。
- 开始新剧情或读档时，复用桌面音频设备和原生流。
- 其他子树进行转场或遮罩时，独立效果结果仍可复用。
- 顶点输入或混合方式不同的效果变体共用 WGPU 着色模块和布局。
- 桌面着色器共用统一分支的计算，用有序循环计算大量加权采样值的总和，减小着色器体积。
- 桌面将完全不透明的 sRGB 图作为 8 位纹理直接上传，透明图继续使用线性预乘存储。
- 按块复制已对齐的不透明图，省去再次清空桌面上传缓冲。
- 已驻留的桌面图片跳过上传准入，缓存只发布已完成的新上传。
- Vulkan 采用 64 MiB 分配块，减少桌面创建图片时的大额分配停顿。
- 预取可复用最近上传的图片，省去再次读取和解码。
- 从 PNG 头部直接预留桌面 RGBA8 输出，在一次后台请求中解码。
- 再次出现的前景图可复用 GPU 资源时，保留待完成预取。
- 预取靠近视口的定尺寸图片，让入场动画复用已解码美术。
- 仅为确实需要的渲染组计算字形墨迹边界。
- 按需回收空闲图片存储，先释放退休存储，再释放最久未用的纹理。
- 虚拟列表已挂载行复用图片依赖索引。
- 不可变挂载上的跨块读取复用已解析的归档条目。
- 剔除被边界内完全不透明的图片裁剪区域覆盖的绘制。

### 修复

- 图片变为可见后继续原有预取，包括共用图集页。

## 0.3.10 — 2026-11-11

### 变更

- Vita 播放器版本设为 `00.40`，Title ID 改为 `REELVITAP`。Vita 将其作为独立 LiveArea 图标安装，沿用 `ux0:/data/reel/` 下的游戏库和存档。

## 0.3.9 — 2026-11-10

### 新增

- 滚动视口及原生滚动条支持纵向按行停靠。

### 变更

- Vita 启动器改用双列游戏库、更清晰的选中状态和随情境变化的手柄提示。圆圈确认，叉键返回。
- 桌面客户区始终以物理像素为准，独立于逻辑画布和显示缩放。
- 完整发行包导出到 `dist/<target>/<profile>/`。将原有的 `build/export/` 包移动到 `dist/` 后再执行 `reel clean`。
- 桌面网格、精灵实例、覆盖率和遮罩混合管线复用着色器模块。
- 启动时及首次使用遮罩时，并行构建独立的桌面渲染管线。

### 修复

- 在创建桌面遮罩管线之前检查设备纹理绑定上限，超出上限时拒绝。

## 0.3.8 — 2026-11-10

### 新增

- 支持不限制动画采样频率，空闲场景仍按事件重绘。
- Windows、Linux 和 macOS 共用桌面资源覆盖和转换规则，支持单独的目标覆盖。
- 播放摘要加入整个区间的提交次数和内存峰值。

### 变更

- 存档槽默认以历史中的最后一句台词为标题。

### 修复

- 直接复用已准备的图集页，无需打开源图解码器。
- 后台资源、存档和媒体完成后唤醒桌面事件循环，无需窗口发起重绘。
- 桌面的绘制和合成管线变体共用 WGSL 着色模块。
- 配置表面时预热首选桌面渲染档，其他档的管线按需准备。
- 已就绪的读档恢复步骤在同一宿主时间片内运行。
- 已提交的行窗口不变时保留虚拟列表几何版本。

## 0.3.7 — 2026-11-10

### 新增

- 通过 `stage.input().buttons` 公开手柄按钮显示标签。
- 增加按额度执行的字面字符串分割和替换。空模式按 Unicode 语义处理。
- 桌面资源准备时检查 MP4 视频档次，并提示不兼容文件使用视频转换规则。

### 修复

- 为已结束的 `for` 循环之后生成存档续接位置。
- 检查点方法接收者的名义类型无法证明时，说明如何添加类型标注。
- 将节点块中的任务启动、派生表达式中不安全的宿主调用、已知不可等待的转场结果上的等待定位到各自源码。

## 0.3.6 — 2026-11-10

### 新增

- 为剧情 flow 中已验证的等待和调用生成存档续接位置。
- 游戏可启用从历史菜单跳回近期对白。
- 脚本和着色器支持 `std::math::min` 和 `max`。脚本保留所选操作数的数值类型。
- 桌面可加载静态 WebP，可将其作为纹理、瓦片和图集的准备输入。
- 资源目标规则可将 8 位图片转换为无损 WebP。
- BC 编码超出显示误差门槛时，纹理规则可保留原图。

### 修复

- 存档捕获共用历史页，减少主线程工作。
- 渲染器等待提交容量时保留待完成的帧捕获。

## 0.3.5 — 2026-11-09

### 新增

- 编辑器大纲显示模块声明和类成员，并提供修补缺失分号的快捷操作。
- 增加可绑定的 `progress_bar`，可自定义颜色并叠加子节点。
- 在当前模块和入口的导入图中查找 Aside 绑定和导出项的引用。
- 从 `src/` 导入项目模块，例如 `use ui::dialogue;`。
- 通过 `tab_bar(on_select: ...)` 在提交前处理标签选择。
- 增加 `tooltip`，在控件悬停或显示焦点时展示提示。
- 用 `...items;` 将数组或元组展开为组件子节点。
- 表字面量支持 `{width, height}` 等字段简写。
- 增加绑定默认返回操作的 `input(on_back: ...)` 和用于回调结束页面的 `Scope.wait()`。
- 增加 `PageStackNode.select`，在页面构建后提交最近一次选择。
- 支持在 `let` 和 `for` 绑定中解构对象字段。
- 编辑器补全图片拟合、采样和滚动越界行为的可用值。
- 组件包装可通过 `value_of` 读取普通值或绑定值。
- 增加会短路的集合谓词 `first_where` 和 `any`。
- 根据条目来源，在带 key 列表的内联回调中补全条目和行字段。
- 滑块可组合自定义轨道及滑块节点，并共用控件输入几何。
- 用 `image_skin` 按控件交互状态选择图片及图集区域。
- 按已呈现边界在滚动视口中显示已挂载节点，可指定边距及动画。
- 用 `get_or_insert_with` 惰性初始化缺失表项。
- 用 `{node: Node, caption: TextNode}` 等结构化表类型标注具名返回值。
- 用字符串字面类型约束菜单结果等取值，编辑器可补全有限选项。

### 修复

- 从项目模块导入的签名可解析 `Node` 等预导入类型。
- 比较 null 或使用 `??` 回退表达式时保留已知类型。
- `if` 分支提前退出后保留守卫细化的类型。
- 最末的静态记录展开可直接作为具名参数。

## 0.3.3 — 2026-11-09

### 变更

- 原生调用使用验证包时的宿主注册绑定，省去启动时第二次查找注册表。
- 一次绑定并验证外部文本，供代码执行和续接恢复共用。
- 将转场数据直接交给帧编译器。命中本地化回退模板时复用模板，免于分配缓存 key。
- 着色器生成、分支分析和访问范围分析共用内联操作数列表。
- 直接从本次采集构建性能摘要，无需重读已生成报告。
- 清理存档时复用代次路径，由单一所有者持有暂存目录。
- 在每卷归档内复用压缩缓冲，按写入字节数报告导出大小。
- 音频转换已填满整个回调缓冲时，跳过额外的设备缓冲清零。
- 编辑器磁盘源码使用有界 LRU，宿主绑定时索引原生声明。

### 移除

- 移除早期 Aside 执行实验的环境变量开关及三个临时 VM 基准测试。
- 回调和等待结果统一用 `host_resume_value`，移除旧别名 `host_callback_value`。
- 移除从缺少会话诊断、区间边界或 VM 阶段分类的旧跟踪推导性能计数的支持。

## 0.3.2 — 2026-11-09

### 新增

- 增加 `std::math::clamp`，用于包含端点的数值范围，精确比较整数和浮点数。

### 变更

- 在有界存储块内直接填充增长中的 Aside 数组。发布新长度前，每块对重复值验证一次。
- 重复查询整数键时复用已验证的表位置。
- 将数组接入响应式模型时按存储块扫描，跳过标量条目和重复引用。
- GC 批量扫描和清空存储块，同时遵守边和工作额度。
- 滚动时复用虚拟列表行测量。输入或布局改变请求状态时发送滚动反馈。
- 桌面性能采集默认省去定期写入脚本跟踪，开启诊断跟踪后可写入。

## 0.3.1 — 2026-11-09

### 新增

- 可恢复交互和普通 flow 调用共用一种 `point` 声明，由编译器生成续接布局。
- 从 Root 的普通默认参数推断 State。新游戏对默认值求值，读档直接传入恢复状态。
- 通过当前 Root 代码及稳定剧情 key 读档，跨代码更新保留带类型的状态、对白显现、选项及历史。
- 用 `run_flow` 的可选 context 传入当前 Root 的服务，读档时将仍在使用的别名连接到重建的视图和回调。
- 逻辑状态图保留共用的 image/stack 引用、直接属性绑定，以及叶子补间、延时和时钟的进度。
- 增加可组合的原生滚动条，支持自定义轨道和滑块内容、有界滚动、指针捕获、键盘和手柄输入、无障碍范围操作。
- 稳定续接元数据在源码编译、ASB 发行构建、外部文本绑定及发行重编码中继续保留，并经过验证。
- 已静态解析的脚本方法调用可作为稳定续接点，从当前剧情 context 恢复接收者。
- 公开 `saves.can_capture()`，让菜单在支持的位置启用存档。
- 为嵌入宿主加入有预算的类型状态图与业务续接捕获、恢复 API，保留当前类行为、共享引用和新增字段的默认值。
- 增加原生 `page_stack` 和 `tab_bar`，支持延迟构建并保留页面、共用构建任务、自定义标签内容，以及键盘和手柄导航。
- 支持可选的触摸越界滚动和原生回弹动画，逻辑滚动位置保持在合法范围。
- 逐帧性能计数加入实际选择的桌面渲染质量档。
- 增加共用节点属性 `preload`，以低优先级 IO 和有界空余驻留额度准备隐藏的已挂载图片及效果来源。
- 性能采集记录着色器创建、图片上传准备和表面获取的耗时。
- 性能采集记录音频设备检查、格式查询和原生流控制的耗时。
- 性能采集分别记录字体轮廓、描边展开和透明覆盖扫描的耗时。

### 修复

- 每个 flow 的各个 point 共用续接分析，缩短长章节构建时间。
- flow 内共用相同续接布局，减小 ASB 和驻留元数据。
- 检查点位置使用紧凑记录，并按函数 ID 引用当前被调函数。包含早期开发检查点表的 ASB 须重建。
- 在隔离的读档恢复过程中拒绝窗口修改，让 Root 可继续准备视图。
- 视图通过批量属性绑定连接源对象时，保持进行中的补间。
- 虚拟行修正实测范围时，滚动条从修正后的偏移继续拖动。
- 在调用、带类型的绑定、赋值和返回中，从预期函数类型推断内联匿名函数的参数及结果，包括原生页面和标签工厂。
- 虚拟列表锚点反馈和布局限幅时保留作者的滚动动画，显式输入仍可接管。
- 性能标签变化时，近期帧样本和历史慢帧分开保留。
- 恢复 VM 快照时保留身份 key 的顺序，使保留的列表、页面缓存和进行中的按 key 排序继续运行。
- 虚拟列表视口正确穿过嵌套容器、裁剪和变换，使用索引维护滚动所有权，定位和图片就绪检查使用相同视口。
- 较小的已完成上传填满桌面暂存缓存时，优先保留可复用的大型图片上传缓冲。
- 桌面默认 GPU 资源和离屏目标各 1 GiB、瞬时渲染数据 64 MiB、已解码 CPU 资源 512 MiB，均在相应限制内按需分配。
- 配置桌面表面时准备通过准入的视口大小临时目标及已映射上传缓冲，供首次转场和多图页面复用。
- 隐藏预取驻留与字体及可见资源分别计量，同时遵守源内存总上限。
- 减少构建虚拟列表视口以外的行，同时保留补充缓冲阈值、实测行高锚点和固定导航行。
- 切换桌面渲染质量时保留临时目标，在共用目标预算内跨档回收空闲分配。
- 多张图片组成的有序稳定来源可复用已生成像素的效果结果，桌面和 Vita 共用依赖及生命周期规则。
- 在性能时间线记录冷页面准备。合并相同就绪状态，保留发布和呈现边界、回调间隙和淘汰数。
- 等图片和字体就绪后再发起重绘，省去加载期间重复的 UI 工作。
- WGPU 随后绘制时复用保留场景准备阶段已上传的字形。
- 桌面 RGBA8 上传用精确的通道及 alpha 查询表做转换，并分批复制至已映射 GPU 缓冲。
- 大型桌面图片转换由 Rayon 线程分工处理互不重叠的像素行，保留像素值与上传内存限制。
- 恢复已有桌面音频流时复用设备查询客户端，省去 UI 声音的重复能力枚举。
- 启动时准备 WGPU 覆盖率管线，首个裁剪页面可复用。
- 桌面和 Vita 共用文字路径只展开一次描边轮廓，同时用于边界和栅格化。
- 准备保留转场时保留可复用的中间目标，冻结输出不进入临时复用池。
- 临时渲染目标在已有预算内保持驻留，直到分配压力或生命周期清理回收，避免短暂停用后反复分配。
- 桌面 GPU 缓冲和纹理采用 WGPU 的性能分配策略。
- 收到重复窗口尺寸通知时保留呈现表面和已接受的输入几何。
- 配置输出时准备停止状态的桌面音频流，首个声音直接复用。
- 按实际物理显示比例，以半倍频程档位设置字形图集大小，缩小画布同样适用。
- WGPU 按队列顺序读取已提交的转场快照，生产者资源保留到 GPU 完成。
- 段落移出视口的行内范围时跳过字形记录，仍考虑字体外伸、装饰和注音边界。
- 跳过绘制视口外的图片，避免隐藏页面发起 GPU 图片上传。
- WGPU 图片上传耗尽本次准备额度时保留渲染缓存，只在实际分配压力下回收。
- 使用更小的并行转换批次，将桌面图片上传工作分配给空闲线程。
- 桌面每次图片准备可用 64 MiB，在现有 GPU 资源预算内减少打开多图页面时的完成唤醒次数。
- CPU 字形准备与桌面及 Vita 的图集上传分离，每段字形仅解析一次字体租约。桌面在有界 Rayon 线程中批量处理不同的缺失字形，栅格暂存由渲染器持有。
- 桌面截图使用独立于显示视口的目标。缩略图捕获期间保留目标及几何缓存，实际预算吃紧时再回收空闲缓存。

## 0.3.0 — 2026-11-03

此版本确立引擎、Aside 工具链和播放器的开发基线。

### 新增

- 在正式播放器内采集性能数据。使用 `reel-dev perf` 在桌面和 Vita 准备运行、收集帧与 VM 耗时并汇总结果。

### 变更

- 减少 VM 调用帧搬运及重复方法查找，为派生值和直接原生调用增加精简执行路径。
- 复用保留的场景数据和中间效果目标，并将效果的处理范围裁到必要区域。
- UI 树从递归查找改用扁平的 `tree_arena` 存储。
- LRU 缓存、图集装箱、源码行索引、命令解析、目录遍历和桌面临时文件使用有维护的库。
- 启动器偏好存入 `launcher.json`。原有 TSV 偏好须在启动器内重新设置。
- 更新 Vita 后端依赖，加入目标视图、写入区域和对保留资源的 GPU 使用者的显式跟踪。
- 工作区包版本统一为 0.3.0，Vita 包元数据统一为 00.03。

### 修复

- 存档捕获和恢复时转移大型会话所有权可能造成的 Windows 栈溢出。
- 阅读暂停及恢复时的对白显现和自动推进计时。
- 索引存储及资源预留的描述符计量。
- 舞台未覆盖区域的背景改为黑色。

# Reel 2.0 重构执行路线图

本表把 `reel_v2_revised_plan.md` v2.2 终稿拆成可独立审查的工作项。它是 `gemini/engine-overhaul` 的唯一进度表。保留原稿，执行以 v2.2 裁决为准。旧蓝图只供查阅背景。

| 固定参照 | Rust 文件 | 非空行 | 非测试 | 测试 |
|---|---:|---:|---:|---:|
| 对照 `7762bd58` | 1,632 | 547,033 | 322,152 | 224,881 |
| 接手 `5378be58` | 1,595 | 538,235 | 319,785 | 218,450 |

起点实测来自 Windows x64。全工作区 3,123 项通过、41 项失败，文档测试 18 项通过。43 项 release 基准相对对照版的等权几何平均提速 2.50×。起点数据不代表任何里程碑已经通过。

## 如何接手和交付

1. 每次接手先读本表、`AGENTS.md`、[引擎架构](engine-architecture.md)（[中文](engine-architecture.zh.md)）与 [Aside 语言](aside-language.md)（[中文](aside-language.zh.md)），再核对 `git status` 和最近提交。按顺序处理首个未勾选项，阶段验收未通过不得越过。
2. 同一份状态全引擎只由一层决定，逻辑目标与已接受呈现之间只交接一次。每项先明确归属、允许修改的目录、接口版本、依赖、删除范围、行为与性能验收。默认限于本节列出的 crate、对应测试、配套文档与变更记录，不新增依赖。允许破坏旧 Rust API、字节码及存档格式。先同步涉及的中英契约，再改变对外行为。
3. 每项实现和删除一起完成。运行对应验证，请独立子代理只读审查实际差异，处理发现后复测。通过后只勾该项，连同代码做一个可独立审查的本地 Git 提交。提交主题带条目编号，正文记录验证、范围与未验证部分。使用项目现有作者和提交者身份。提交后核对差异、身份和工作区。
4. 不勾选未验证、部分完成或受阻的项目。测试失败先区分真实行为回归与旧实现专属断言。不得跳过、忽略、降低门槛、虚报设备验证或通过移动代码伪造净减。日志、基准和截图放 `target/reel-artifacts/`。进度可用 `git log --oneline -- docs/overhaul-roadmap.md` 追溯。
5. 更改铁律、里程碑顺序或验收目标前先与项目作者商量。其他实现决定按本表推进并汇报。若条目回归，重新打开对应项，修复并复验。

## 每次提交前核对八条铁律

1. 创作自由优先。剧情、UI、效果、音视频、Meta 演出与嵌入游戏统一使用 Stage、Scope、Aside。
2. 复用 `reel-ui`、`reel-text`、`reel-audio`、`aside-syntax`、logos、wgpu、lyon、symphonia、image，保留借用来源与许可。优先用 hashbrown、smallvec、postcard、lz4_flex 和 Lua 5.4、Luau、QuickJS、Wren 的成熟设计。
3. 边界校验一次，内部以 Rust 类型、所有权和借用守住不变量。禁止叠加裸索引、堆、代次、挂接和位图校验。
4. 重写主路径。禁止投机旁路、平行实现、逐步骤对照、微阶段状态机和假计数器回放。
5. 只给大块物理资源计预算。短命容器、帧内栈、网格与元数据零逐次加锁计费。
6. 目标为 8 B Value、24–48 B 堆对象、≤64 B FrameOpHeader、平面载荷与开放寻址哈希。
7. `aside-vm` 保持 `#![forbid(unsafe_code)]`，最终不感知剧情、舞台、存档或回退。

   项目作者在 v2.2 之后补充授权，确有必要时允许局部使用 `unsafe`，不得滥用。写清安全前提、由谁保证和如何验证，在使用点标注 `// SAFETY:`。当前保留已有 `forbid(unsafe_code)`，如需调整，仅随具体用途说明理由和影响范围。

8. 文档只陈述已实现的契约，未落地内容标明目标。测试覆盖语义、用户行为、资源上限、存读档、回退及性能回归。

## 十条实现红线

| 范围 | 唯一允许的边界 |
|---|---|
| 代次回绕 | `gen == u16::MAX` 的槽释放后不回空闲链，≤10 行，无额外表、位图或状态机 |
| 堆容量 | 单线程 `used_bytes`、`limit_bytes` 与一个 ≤20 行的 `charge_delta(old_cap_bytes, new_cap_bytes)`，不加票据、预留守卫、重叠账本或逐元素锁 |
| 宽操作数 | 固定 u8 寄存器，每函数 ≤255 个，超限报源位置。唯一 24 位扩展字 ExtraArg。禁双解码器、多轮验证器、复杂 SSA 框架 |
| 剧情隔离 | 深拷贝入口数据，静态禁止剧情段写可变模块全局。宿主入口只用 `is_seeking` 与四种 ReplayPolicy 分流。禁对象图染色、防火墙、沙箱或通用事务 |
| 剧情交接 | StoryRunner 核心、存档与跳转合计 ≤1,200 行，最多 Idle、Live、Seeking、Committing 四态。禁止换名重建 CheckpointLoad |
| 宿主声明 | 复用 NativeBinding 表或宏，增加 Pure、Recorded、LiveOnly、Forbidden 四类策略。删除平行字符串清单，禁独立代码生成器、DSL 或反射注册 |
| 发行卷 | ASB 头逐卷存 `(kind: u8, byte_len: u64, index_hash: [u8; 32])`，挂载即比对，≤80 行，禁树形协议与多轮握手 |
| 帧命令 | 一个结构体，ops 与 3–4 个普通载荷 Vec，u32 下标。帧内追加，帧末可复用时 clear，≤150 行。禁代次、空闲链和自制分配器 |
| 物理预算 | BudgetPool 仅保留 try_reserve、release，≤6 个物理域枚举。禁 Ticket、LeaseLedger、DeallocProbe、ReadDeadline 微记账 |
| 全局纪律 | 禁全局事件总线、第二棵常驻场景树、第二台常驻 VM、任何 `#[cfg(test)]` 生产计数器和新造的 `*Ledger`、`*PolicyEngine`、`*Oracle`、`*Envelope`、`*Audit`、`*Tracker`、`*Shadow*` 包装层。Rust 单文件 ≤1,500 行，含单测 ≤2,000 行。旧实现及专属开关、报表、测试同批删除。每个里程碑非测试行数必须净减 |

## M0.5 修复起点回归并恢复全仓通过

范围为 `aside-vm`、`aside-compiler`、`aside-host`、`aside-std` 及受影响的 `reel-{engine,player,cli,dev}`。本阶段以现有 B01 与 REELCHK2 路径复现和修复，旧链按 M3 删除。

- [x] **M0.5-01 具名实参**　在 `executor/script_frames.rs` 与 `executor/scalars.rs` 两个窗口入口排除有名称的调用。验证源码求值顺序及 `pair(b: 2, a: 1) == 12`，有无截止时间均正确，位置实参与默认值保持正常。
- [x] **M0.5-02 增量 GC**　`executor/mod.rs` 与 `gc.rs` 按稳定任务槽扫描，标记收尾重扫活跃栈，处理新建、复用与开放捕获。双任务仅用参数持有数组时在增量步骤间换任务，逐根预算及默认预算下两者均存活。
- [x] **M0.5-03 跨任务读取**　从 `executor/resume/capture.rs` 显式读取目标任务栈，查清其他非活动任务读取。原 15 个越界场景全部通过，栈长度相同也不能串值。
- [x] **M0.5-04 容量配额**　`payload.rs`、`heap.rs` 与 `heap/dict/index.rs` 按实际容量增长与释放收费。复测 storage 的活数组用例和 3 MiB 下 8 个受根保护数组轮流 push/pop 65,537 个元素。不能留下未计费容量，拒绝扩容时保持原值。
- [x] **M0.5-05 截止时间**　取消 Call/Return 在 deadline 下绕开内联的分支，按 `clock_steps` 定期验时。对照无截止与真实 2 ms 切片的结果、调用耗时、最长让出时间，保证取消与超时不多执行操作。
- [x] **M0.5-06 存档复制**　定位 `project_scenario_copies_saved_state_without_capturing_current_state` 的 90 秒超时，确保复制已存状态且不捕获当前局。复跑 CLI 全部九个项目场景。
- [x] **M0.5-07 粒子等待**　复测窗口暂停、恢复后生产者仍能推进，等待者被唤醒，故事能进入 Finished。
- [x] **M0.5-08 清理失效测试并修完余项**　删除 `execution/source_contracts.rs` 的旧分块计数断言，保留求和与 Unicode 插值结果。逐一复核 classes、execution、extension、executor、storage 和引擎、播放器剩余失败，保留故障、预算、取消与终态语义。
- [x] **M0.5-09 宿主字段回归**　定位 `named_host_fields` 约 50% 的耗时增长，改主路径。按相同输入与版本交替复测，核对宿主方法及 reactive，给出对照原始样本。
- [x] **M0.5-10 文档与复核**　纠正引擎与语言核心中英文文档的现状和目标界线。确保四组独立复现、43 项、2 ms、内存和分项行数均有可复跑命令。
- [x] **M0.5-G 阶段验收**　全工作区和文档测试零失败，具名参数、增量 GC、跨任务存档、物理容量四组独立复现全过。核对起点 41 项处置及本阶段非测试净减，提交五项汇报后再进入 M1。

## M1 完成 Aside VM v2 核心

范围为 `aside-vm`、`aside-host`、`aside-std` 及相应编译器与引擎调用方。验收同时覆盖吞吐和带截止时间的执行。

- [x] **M1-01 主循环**　将 MemberGet、MemberSet、IndexGet、IndexSet、IterAdvance 内联到 run_body_loop，删除重复解释逻辑，复测可观察字段、索引和迭代顺序。
- [x] **M1-02 调用与捕获**　统一求值、绑定、返回和异常退出。仅同序且无展开、重排、转换时重叠栈顶窗口。按栈偏移管理开放 upvalue，关闭、取消与 GC 后值正确。
- [x] **M1-03 移除 FrameSlots**　迁移 NativeFrame、全局、常量、交付和相等性根。所有活跃栈与开放捕获的标记收尾正确后删除栈写屏障、旧窗口分配器及 `frame_slots*` 全链。复测等待、恢复与跨任务清理。
- [x] **M1-04 值表示**　落地安全 Rust 的 NaN-boxed Value(u64)。规范 NaN 与零子标签互斥，有符号 48 位内联，超界 i64 可失败装箱，保持比较、哈希与溢出。ObjRef 为 u16 代次与 u32 下标，HeapId 只在宿主 RootHandle，随机状态改为原生存储。
- [ ] **M1-05 紧凑对象**　24–48 B 槽与稀疏冷元数据。Array 用 Vec，Dict 用 hashbrown 下标与有序条目，Instance 用 ShapeId 与紧凑字段。核对扩缩容、插入顺序、继承和可观察写入。
- [ ] **M1-06 五态执行**　38 个 ScriptPhase 与 20 个 NativePhase 收敛成 Running、HostCall、Waiting、Fault、Done。fuel 覆盖回边、调用、分配、大容器及长直线段。同步删除 scalars/tests、call_plans/tests、script_frames/tests、native_plan_tests 四处旧对照实现与专测，保留行为验证。
- [ ] **M1-07 响应式图**　精简 bind、derive 的依赖记录与传播，验证动态依赖替换、周期错误、同值写和撤销。
- [ ] **M1-G 阶段验收**　Value 恰为 8 B，ObjectSlot ≤48 B，`frame_slots*` 为零，基准和 2 ms 模式双提速。执行通用验收与五项汇报。

## M2 编译器、字节码和大剧本

范围为 `aside-{syntax,compiler,vm,std,host,lsp}`，同步 `reel-{package,engine,cli,editor,player,web}` 的编译、发布和加载边界。新格式整条替换，不维护旧解码器。保留 root、state、flow、point、run_flow 到 M3。

- [ ] **M2-01 指令格式**　先定 B01 后继格式与字节码文档。实现 32 位主字 ABC、ABx、AsBx、sAx 及唯一 ExtraArg。验证 255/256 寄存器边界、宽常量、远跳、异常与源码位置，拒绝进入扩展字。
- [ ] **M2-02 常用指令**　落地 LoadInt16、AddIntImm、LtIntImm、ForRangeInit、ForRangeStep、GetFieldIC、SetFieldIC、CallMethodIC、CallFast、CallNamed。按站点复用缓存，验证多形态、写入与失效。
- [ ] **M2-03 直接落位**　表达式直出目标寄存器，默认参数在函数入口内联求值，静态具名参数按绑定槽排列且保持源码求值顺序。补 MakeConstTable 与 MakeConstArray，验证大字面量实例互不串改。
- [ ] **M2-04 移除清理 pass**　循环头 LoadUninit，捕获块发 CloseUpvalues，跨 await 的死槽清 Null。验证重复绑定、闭包存活、挂起期间回收后删除 Clear、Clear2、Clear3 及旧清理 pass。
- [ ] **M2-05 静态内存**　外置文本存 u32 偏移和长度，压紧常量池。用同一大剧本拆测代码、常量、元数据、文本、索引、解压和加载峰值，随后删除 CodeStore 并复测常驻与随机跳转。
- [ ] **M2-06 语言整理**　统一内置类型命名并清除 table 残留，保持 trailing children、bind/derive、enum match、插值、async/await 和自定义 shader。编译、补全、示例和诊断同步。
- [ ] **M2-G 阶段验收**　Aside 纯解释器禁用 JIT，43 项 release 等权几何平均较 `7762bd58` 提速 5×–15×。循环、函数和方法在 Benchmark 与 2 ms 模式下均追平或超过 CPython 3.14 无 JIT。Havlak 峰值大幅下降，大剧本静态常驻约 15–20 MB，报告物理峰值。执行通用验收与五项汇报。

## M3 StoryRunner 与一次性切换

范围为 `reel-{engine,player,media,audio,storage,package,cli,editor,web}` 和旧链涉及的 Aside crate。剧情存读档只有新入口，普通脚本可独立运行。将依赖同一切换的工作放在同一批交付，不发布双轨过渡版本。

- [ ] **M3-01 宿主声明**　签名、处理、文档、编辑器元数据与四类 ReplayPolicy 同源，删除 registry、source、routes 的重复清单。语言层无剧情依赖。
- [ ] **M3-02 入口与隔离**　story.play 先消费当前宿主票据，停驻父任务再运行前台剧情，验证全程不占交付槽。仅可保存段隔离可变写入，入口数据深拷贝，禁止通过全局或捕获改写现场。不保存 main 栈。
- [ ] **M3-03 存档与历史**　记录 game_id、format_ver、story_ver、chapter_id、entry_state、已完成 events、pending_target、reading_presentation、history_prefix、thumbnail。事件含 site_id、occurrence、kind、key_or_guard、outcome_or_err。历史按条数和实际字节双限，改选成功后才截断。
- [ ] **M3-04 跨版本反例**　稳定站点与选项 key 支持改字、翻译、调序及增删纯表现。影响计算的更改强制升级 story_ver。版本或事件不符走作者迁移或拒绝并保留旧局，即使事件顺序未变也不能静默改分数。
- [ ] **M3-05 等待与外写反例**　重放只消费记录的结果和错误，事件缺失、多余、错序即中止。核对选择等待中的回调、持久化只写一次、迟到完成不唤醒旧任务。独立 persistent 不回退。
- [ ] **M3-06 小游戏反例**　story.record 在临时作用域运行，返回可序列化结果，剧情数据变化放在回调外。局中存档使用作者提供的可重入数据。验证 allow_save 和 allow_rollback。
- [ ] **M3-07 原地跳转**　同一 Session 最多一个跳转。暂停旧剧情，保持画面和 BGM，隔离快进并准备目标资源与声位。候选和表面代匹配且桥接接受后交接。提交前失败丢草稿保旧局，回收时按物理释放还额度，不重启 VM 或音频设备。
- [ ] **M3-08 媒体交接**　仅明确持续且资源版本、逻辑槽、区间、循环、队列和时间策略相同的 BGM 续播。Vita 换视频以接受预制封面为提交点，释放旧解码器后再启动新视频。提交后启动失败保留封面并报告播放错误。
- [ ] **M3-09 同批删旧链**　删除精确 snapshot、resume 全链、编译器 pass、包元数据、root/state/flow/point/run_flow、CheckpointLoad、候选 Session 和逻辑对象图专测，同步移除旧工具、样例及声明。检查正常构造、阅读、历史与外写行为。
- [ ] **M3-G 阶段验收**　三类反例全过，StoryRunner 总计 ≤1,200 行、≤4 态。热回退、长跳、冷读分别测请求到可提交、到桥接接受、到音频切换，报 p50/p95/p99/max、超限次数和峰值内存。热回退从请求到接受目标帧 <5 ms，不重复累加，不含下一帧 VSync 等待。核对续播和提交前失败保旧局。执行通用验收与五项汇报。

## M4 三层所有权与字段增量

范围为 `reel-{engine,player,media,audio,core,package,storage,editor,cli,dev,ui,text,android,web}` 及共用项目分析与 VM 变更通知。

- [ ] **M4-01 拆解 SessionVm**　Session 统一管理 VM、任务、Scope、Stage、阅读、动画、按需运行的 StoryRunner 及逻辑媒体意图。单一 step 接收时间、已接纳输入、结果和回执，输出舞台变化、异步请求、唤醒与终态。同步调用直接返回。
- [ ] **M4-02 删除重复驱动**　Player 独占输入路由，持已接受视图、候选帧与表面代、渲染资源、长期媒体服务和共享资源卷租约。Platform 持原生窗口、表面、时钟、输入设备与存储。移除 PlayerSession、StoryRuntime、AsideSessionUi、SessionUi 的重复编排。独立验证 Web 手势、Android 表面重建、桌面设备切换与 Vita 限制。
- [ ] **M4-03 预览与清理**　诊断改跑普通 Aside 样例，删除 preview 分支及 16 个专测。根游标收回 Scope，删除 OwnerRetirementView 和镜像上报，仅等本代仍持有的工作。保留撤销、终态、手柄和续播回收验证。
- [ ] **M4-04 编辑与构建**　编辑器和打包共用目标音频、effect 检查及源码位置，覆盖未选平台分支、跨模块 shader 和未保存源码。
- [ ] **M4-05 挂载与传输**　消除原生 RTP 重开及索引重复解析。ASB 逐卷校验 ≤80 行，拒绝同名同长混代。独占完整字节在 VM 接纳后移交并退还输入额度。验证受限容量下第二次读取可继续。
- [ ] **M4-06 投影与动画**　VM 通用字段通知，Reel 按 schema 合并脏掩码。Rust 原生轨道采样，同值脚本写仍取消补间，失败写不夺权。实测 1、512、513 次单属性更新均无全量重读，核对共享依赖和最终值。
- [ ] **M4-07 呈现与输入**　Player 按最后接受视图路由输入，收到匹配候选帧与表面代的接受回执后才更新命中几何。优化 presented_geometry，拒帧保留旧视图并从权威 Stage 补投，修复无障碍更新丢失。按下锁定目标、权限和 Scope，释放基于接受视图复核。动画不中断拖动，按钮与翻页互斥。
- [ ] **M4-G 阶段验收**　跑通编辑诊断、成套打包、动画与选项、BGM 与小游戏、存档、改文案读档、回退改选、拒帧或预算不足保留旧画面。复核三组单属性压测。执行通用验收与五项汇报。

## M5 UI、渲染与粗粒度预算

范围为 `reel-{ui,render,text,player,core,dev,media,audio,engine}` 与相应平台适配、验证工具和文档。

- [ ] **M5-01 帧命令**　落实 ≤64 B 的 FrameOpHeader 与平面载荷 Vec，存储实现 ≤150 行。验证 Group、Draw、Clip、Context、External、转场与归档保真，统计整帧字节、容量、分配、在途峰值和回放耗时。
- [ ] **M5-02 实时帧**　移除同一调用内空转的 FrameBuild::step 循环，保留真实跨帧准备、作用域校验与失败释放。普通 VN 场景由同一计划省略空效果。
- [ ] **M5-03 后端热点**　实现满足设备对齐的 WGPU 动态 uniform 环形缓冲，复用 Lyon 剖分器和 GXM 字形暂存区，清零有效区域。测常规、遮罩、合成与呈现的实际分配。
- [ ] **M5-04 共享调度**　gpu 与 gxm 复用高层回放及缓存，trait ≤15 个方法。隔离特效反馈历史，拒帧不污染，设备错误与同步留在各自后端。
- [ ] **M5-05 大块预算**　移除小容器、Mesh、临时栈与 ReadDeadline 的微记账。以 ≤6 个物理域覆盖 VM、图片、解码工作区、PCM、视频帧、GPU 纹理与 RT、归档块。保持队列有界、暂停与倍速、公平调度、撤销和真实峰值。音频回调零分配、零 I/O、零主线程等待、零重资源最后释放。
- [ ] **M5-06 收拢工具和文档**　移除 frames_counts、frames_vm、vm_steps、dealloc_probe、遗留报表和失效命令。核对原始测量可复现、中英文契约一致、设备状态如实标注。
- [ ] **M5-G 最终验收**　全仓和文档测试全绿，总非空 Rust 行 22 万–28 万，分列测试与非测试变化。复核前序所有门槛、帧时间、回退延迟、物理内存和实机结果，完成最终五项汇报。

## 通用验收与汇报

### M0.5 独立复现

以下命令分别验证具名参数求值顺序与绑定、增量标记中切换任务、跨任务捕获与恢复、活数组容量与释放。跨任务组包括两种入口。后续按计划拆除旧接口时，同批更新受影响的命令。

```powershell
cargo test --locked --offline --profile ci -p aside-compiler --test execution named_arguments_bind_by_name_after_source_order_evaluation
cargo test --locked --offline --profile ci -p aside-compiler --test execution task_switches_during_incremental_gc_preserve_both_argument_stacks
cargo test --locked --offline --profile ci -p aside-compiler --test resume detached_capture_cursor_interleaves_roots_and_rejects_an_advanced_wait
cargo test --locked --offline --profile ci -p aside-vm --lib restore_bound_native_call_while_another_task_is_selected
cargo test --locked --offline --profile ci -p aside-vm --test storage live_arrays
```

### 阶段复核

从仓库根执行。只用 Aside 解释器。按锁文件和项目工具链构建，完整实机验证需要在相应设备运行。

```powershell
cargo test --locked --offline --workspace --all-targets --profile ci --no-fail-fast --quiet
cargo test --locked --offline --workspace --doc --quiet
$rev = git rev-parse --short=8 HEAD
cargo bench --locked --offline -p aside-std --bench aside -- --warmup 1 --samples 5 --save "release-$rev"
cargo bench --locked --offline -p aside-std --bench aside -- --deadline --warmup 1 --samples 5 --save "deadline-$rev"
cargo run --locked --offline --quiet --profile ci -p reel-dev --example source_size -- 7762bd58 5378be58 HEAD worktree
```

- 在 `7762bd58` 独立检出中运行同一吞吐命令。将其 `release-7762bd58.json` 放入当前检出的 `target/reel-artifacts/aside-bench/`，当前吞吐命令附加 `--compare release-7762bd58`。核对 14 项 AWFY 与 29 项微基准的规模、脚本和答案。各取中位耗时，以基线除当前的比值算等权几何平均。
- 单调时钟实测 2 ms 截止时间。逐样本报告记录计时、最长 VM 切片、超时次数和 VM 计费峰值。物理内存和实机整帧单独测量。[基准说明](../crates/aside-std/tests/vm_performance/README.md) 包含相同输入的 CPython 3.14 无 JIT 对照。
- 行数统计包含注释。工具按指定 Git 版本或当前已跟踪文件（`worktree`）逐 crate 输出非空行，区分非测试、集成测试、测试专用模块、内联测试及测试专用特性。统计沿用既定基线的语法分类，单独标注 `#[cfg(test)]` 的条件语句和字段初始化等表达式仍可能计入非测试。后续在命令中加入上个门禁提交，非测试行数必须较上阶段净减。
- 每个阶段只在验收齐全后勾选 G 项，并汇报以下五项。

1. 变更文件、接口与提交，删除的旧实现和唯一决定权归属。
2. 总非空行、非测试与测试净变化，注明基线和阶段起点。
3. 铁律、红线、状态数、行数、禁止命名与平行实现自查。
4. 全仓与文档测试、43 项几何平均、2 ms 切片、内存、相关场景与实机结果。缺设备的部分明确列为待真机验证。
5. 尚存风险、未过项及下一阶段阻塞点。

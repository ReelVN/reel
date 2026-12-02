# Aside 语言与虚拟机规范

[English](aside-language.md) · [文档目录](README.zh.md) · [引擎架构](engine-architecture.zh.md) · [Rust 宿主接口](aside-host.zh.md) · [Aside 创作指南](https://reelvn.com/zh/docs/aside-basics)

## 目录

- [1. 范围与实现](#1-范围与实现)
- [2. 语法与求值顺序](#2-语法与求值顺序)
- [3. 值、绑定、相等性与数值](#3-值绑定相等性与数值)
- [4. 对象、集合与键](#4-对象集合与键)
- [5. Tuple 值语义](#5-tuple-值语义)
- [6. Unicode 文本与可变缓冲](#6-unicode-文本与可变缓冲)
- [7. 模式与分支](#7-模式与分支)
- [8. 函数、调用与类](#8-函数调用与类)
- [9. 模块、类型与反射](#9-模块类型与反射)
- [10. 尾随子节点与可观察绑定](#10-尾随子节点与可观察绑定)
- [11. Task、Awaitable 与取消](#11-taskawaitable-与取消)
- [12. 迭代与生成器](#12-迭代与生成器)
- [13. 异常、退出与资源](#13-异常退出与资源)
- [14. VM 与可恢复宿主调用](#14-vm-与可恢复宿主调用)
- [15. 宿主 ABI、属性与标准库](#15-宿主-abi属性与标准库)
- [16. 预算、回收与分片算法](#16-预算回收与分片算法)
- [17. 快照、恢复与版本](#17-快照恢复与版本)
- [18. 编译程序包、构建与工具](#18-编译程序包构建与工具)
- [19. 字节码与执行器契约](#19-字节码与执行器契约)
- [20. 故障记录与生命周期](#20-故障记录与生命周期)
- [21. 宿主集成](#21-宿主集成)

## 1. 范围与实现

Aside 是用 Rust 实现的动态嵌入式语言，Reel 是它的第一个宿主。语言、编译器和 VM 独立于窗口、媒体与舞台实现；源码文件使用 `.aside` 扩展名。入口见 [aside-compiler](../crates/aside-compiler/src/lib.rs) 与 [aside-vm](../crates/aside-vm/src/lib.rs)，保留的语言回归用例见 [Quirrel 夹具](../crates/aside-compiler/tests/fixtures/quirrel/README.md)。

Aside 采用带可选类型注解的动态值，提供函数、类、模块、异常、集合、可观察绑定、宿主等待与执行快照。脚本堆在单线程内协作运行；线程之间传递拥有所有权的数据与稳定身份。

词法语法分析、语义分析、IR、字节码编解码与 VM 共用同一执行模型。宿主可通过 `AnalysisOptions.hosts` 注入全局环境（默认为空），作者声明、局部绑定与显式 `use` 导入优先覆盖。宿主模块可声明编译期标量常量；若普通 `if` 条件仅由常量、字面量、相等比较和布尔运算静态决定，编译器在检查两侧语义后仅发射选中分支的执行代码。

从文件读取项目的宿主可在查找导入时一并为分析准备模块。编译器保留源码标识和整理后的模块，并在宿主继续读取下一个源码文件之前释放语法树。

## 2. 语法与求值顺序

无普通实参时，`component { ... }` 等价于 `component() { ... }`，适用于命名函数、局部函数值及成员/索引调用。`if`、`while`、`for`、`match` 条件头部及 `class` 基类表达式保留外层花括号给控制流；在这些位置带尾随子节点块需加括号。独立的尾随子节点调用语句可省略分号并在换行处结束（链式调用除外）；其余调用、绑定与赋值均以分号结尾。

普通函数使用 `fn`，生成器使用 `gen fn`。普通函数可以 `await`。绑定使用 `let` / `let mut`，闭包使用 `|x| expr` 或 `|| { stmts }`，导入使用 `use`。代码块在无末尾分号时求值为尾表达式，否则为 `null`。`return`、`break`、`continue`、`throw` 须带分号。

```aside
use host::character;

fn add(a: int, b: int = 1) -> int { a + b }

fn main() {
    let mio = character("Mio");
    mio("你好。");
}
```

标识符、源码、注释与文本采用 UTF-8，标识符遵循固定版本 Unicode XID 规则及 `_`。注释支持 `//` 与可嵌套的 `/* ... */`。字符串支持 `\`、`\"`、`\n`、`\r`、`\t`、`\0`、`\u{hex}`、原始串 `r"..."`、插值 `f"...{expr}..."`（`{{`/`}}` 转义）及多行 `"""..."""`。数组写作 `[a, b]`，表写作 `{name: "Mio", [key]: value}`（支持 `{width, height}` 简写与 `{...base, k: v}` 展开），元组写作 `(a, b)`。

在块内语句位置或紧跟闭包参数时，`{name:`、`{name,`、`{"key":`、`{[expr]:`、`{...` 可以引入对象字面量。闭包以展开语句开头，且外层花括号内有结束该语句的分号时，按代码块解析。例如 `|| {name: "Mio"}` 返回一个对象。空对象写成 `({})`，因为 `{}` 表示空代码块。`match` 分支的外层花括号仍表示代码块。闭包参数里的联合类型需加括号（`|x: (A|null)| body`）。

控制流包括 `if/else`（作表达式时必须有 `else`）、`while`、`for pattern in values`、`loop` 以及带标签循环（`label: while ...`、`break label;`）。`for` 每轮迭代创建独立绑定。`a..b`（左闭右开）与 `a..=b`（闭区间）生成步长为 1 的惰性整数 `Range` 迭代器。

表达式按从左到右顺序求值一次。赋值先保存目标容器与键再求值右侧。链式赋值 `a = b = value;` 是语句，先从左到右解析位置、求值一次 `value` 再由内向外写入；赋值不能作为值使用。除非宿主声明事务语义，出错前已产生的副作用保持有效。

声明上方连续的 `///` 注释提供英文 Markdown 文档，供编辑器查询与 `aside` 文档示例校验使用。见 [宿主 SDK](aside-host.zh.md)。

## 3. 值、绑定、相等性与数值

值类型包括 `null`、`bool`、64 位有符号 `int`、64 位 IEEE `float`、不可变 UTF-8 `string`、`Bytes`、tuple、array、table、class、instance、闭包、弱引用与已注册宿主值。`Bytes` 提供 `.len()` 与零基字节索引 `bytes[i]`（返回 `0..=255`，越界报 `OutOfBounds`）。

`let` 固定绑定但允许修改引用对象；`let mut` 与 `mut` 参数允许重新绑定。可变捕获绑定在闭包间共享同一个 cell，不可变捕获可按值存储。读取未初始化名称报错。

```aside
let state = {score: 0};
state.score = 1;
let mut count = 0;
let next = || { count += 1; count };
```

标量按值比较；可变对象、实例与闭包按身份比较；tuple 递归比较。布尔值与数值分开比较。`int` 与 `float` 混合比较采用精确数值关系而不将大整数舍入为浮点；`+0.0`、`-0.0` 与 `0` 相等；`NaN != NaN`。

条件、`!`、`&&`、`||` 仅接受 `bool`。`&&`、`||`、`??` 短路求值。可选链（`?.`、`?[...]`、`?(...)`）在接收者为 `null` 时短路并在括号处停止传播。`is`、`== null` 与 `!= null` 对不可重绑的局部变量和参数在分支、后续短路操作数及分支内闭包中收窄类型。

整数 `+`、`-`、`*`、取负与 `/` 在溢出时报错（含 `MIN / -1`），`/` 向零截断，`%` 取截断余数。混合运算提升为 `float`。除零报错。`+` 接受两个数值或两个字符串。

位运算（`<<`、算术 `>>`、`&`、`^`、`|`）按 64 位二进制补码计算，移位计数须在 `0..=63`。运算符优先级从高到低：后缀成员/索引/调用、前缀 `await ! ~ + -`、`* / %`、`+ -`、`<< >>`、`&`、`^`、`|`、比较与 `is`、`== !=`、`&&`、`||`、`??`、`.. / ..=`、赋值（`??` 与赋值右结合；连写比较或区间需加括号）。

tuple 与联合类型契约在有界栈和工作额度内校验长度、元素类型或分支，校验失败不发布部分写入。已注册的名义宿主类型参与类型注解与 `is`（检查自身及声明基类）。`Binding`（`bind`/`derive`）保留读写权限，`value_of(input)` 读取 `Binding` 或原样返回普通值。

宿主可安装 `aside-std` 提供的数学、格式化与曲线工具；具体导出与契约见 [aside-std](../crates/aside-std/src/lib.rs)。

## 4. 对象、集合与键

容器字面量（`[...]`、`(...)`、`{...}`）先按从左到右顺序求值所有元素或键值，再一次构造；表字面量重复键保留首次插入位置并覆盖为最后的值。

`array` 是可变有序序列（提供 `len`、`append`、`extend`、`insert`、`remove`、`pop`、`clear`、`slice`、`find`、`contains`、`first_where`、`index_where`、`any`、`all`、`count`、`map`、`filter`、`reverse`、`top`、`swap` 及稳定 `sort`）。`array<T>` 在构造及所有写入路径（含经由 `array`/`any` 别名）上强制检查元素契约；`[...items]`、`slice` 与 `filter` 按规范传递或保留元素契约。

`table` 是保留插入顺序的关联映射。点访问及 `has_own(key)` / `get(key, default: null)` / `get_or_insert_with(key, factory)` / `remove(key)` / `keys()` / `values()` / `entries()` / `clear()` 操作自有槽位；同名自有字段优先于内建方法。单键读取检查结构版本（可跨切片容忍其他键重写），整表复制与展开检查完整内容版本。

可哈希键包括 `null`、`bool`、`int`、非 NaN `float`、`string`、`Bytes` 以及元素全部可哈希的 tuple（相等的整数与浮点哈希一致）。不可哈希键报错并指出出错元素路径。

### 共享集合操作规则

- 数组与 tuple 上的 `slice(range)` 使用非负合法索引并共享元素引用。
- 批量编辑（`insert`、`remove`、`resize`、`reverse`、`extend`、`clear`、`sort`）在 VM 预算下准备私有工作副本并原子提交；异常、取消或并发修改（`ConcurrentModification`）保持原容器不变。
- `map` 与 `filter` 在 `NoWait` 上下文按预算切片执行回调并返回新数组，源容器变化时报 `ConcurrentModification`。
- 内建集合与文本方法的签名及英文文档见 [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs)。

## 5. Tuple 值语义

`(a, b)` 为二元组，`(a,)` 为单元素元组，`()` 为空元组（区别于 `null`），`(a)` 为分组括号。Tuple 浅层不可变并共享内部引用，支持 `[i]`、`.len()`、`.slice(range)`、`find`/`contains`/`first_where`/`index_where`/`any`/`all`/`count`、迭代、解构（`let (a, b) = pair`）及位置展开（`f(...pair)`）。结构注解 `(int, string)` 检查精确元数与各元素类型。

## 6. Unicode 文本与可变缓冲

字符串保存不可变的有效 UTF-8，按精确字节序列判等。字节与标量操作均显式命名单位（`byte_len`、`scalar_count`、`slice_bytes`、`slice_scalars`），不裁剪越界边界（`OutOfBounds`）。检索与转换方法（`starts_with`、`ends_with`、`join`、`to_ascii_lowercase`、`to_ascii_uppercase`、`trim`、`trim_start`、`trim_end`、`split`、`replace`、`contains`、`find`、`strip_prefix`、`strip_suffix`）在有界切片内执行，不修改或预先复制大输入。签名见 [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs)。

## 7. 模式与分支

`match` 求值一次输入并按源码顺序匹配分支（`_`、字面量、名称、`(a, b)`、`{field, ..}`、`pattern is Type`、`left | right` 与 `NoWait` 守卫 `if guard`）。`if let pattern = value { ... } else { ... }` 共用同一匹配器。

模块级 `enum`（`pub enum`）声明有限变体与可选具名载荷（`Menu.Back`、`Menu.Load(slot: int)`）。匹配已知枚举类型要求无守卫穷尽覆盖。变体持久身份由模块名、枚举名、变体名及具名载荷字段构成。

解构（`let (a, b) = ...`、`let {x, y} = ...` 及 `for` 绑定）先检查形态并读取字段，再建立绑定。

## 8. 函数、调用与类

位置参数位于具名参数之前；位于调用末尾且静态无重名冲突的 `...{...}` 直接编译为具名实参，动态 `f(...seq, ...table)` 则在展开点浅捕获外层条目后再绑定签名。默认参数在实参求值后按参数顺序每次调用求值，可读取前序参数，禁止 `await`、`yield` 或向外部 `return`。`fn f(a, ...rest)` 将多余位置实参收入新外层数组。

块内局部 `fn` 声明支持互相递归。

类（`class Child: Parent { ... }` 或匿名 `class { ... }`）支持单继承（无环）、`let` 只读与 `let mut` 可写字段、`fn init(self, ...)` 构造器（至多调用一次 `super.init(...)`）、`super.method`、`static` 成员以及字符串成员索引（`obj[name]`）。实例维护 `Constructing`、`Ready`、`Failed` 状态，构造失败的实例不能当作就绪对象使用。读取方法返回强持有接收者的绑定闭包。

## 9. 模块、类型与反射

导入支持分组（`use a::{b, c}`）、命名空间（`use ui::dialogue`）、通配（`use a::*`，不可静默覆盖已有名称）、别名（`as`）和重导出（`pub use`）。宿主提供模块解析与入口；模块初始化按强连通分量拓扑序无等待执行，循环读取未初始化绑定报 `ModuleInitializationCycle`。

类型注解支持 `any`、基础类型、类、已注册宿主类型、联合（`T | null`）、元组、函数类型（`fn(T, U) -> R`）、结构记录（`{x: int, opt?: string}`）、`type` 别名与字符串字面量联合（`"back" | "title"`）。直接传入已知单个可调用上下文的 lambda 可推断参数与返回类型。

静态分析对数组、元组、字符串、类及封闭宿主类型检查缺失成员；动态表与 `any` 在运行时解析。效果限制（`NoWait`、`Init`、`Derived`）及非可等待 `await` 在调用点给出静态诊断。

## 10. 尾随子节点与可观察绑定

尾随子节点块 `{ ... }` 提供立即求值的 `children` 数组参数；块内产生宿主子节点值的独立表达式语句（跳过 `null`）与 `...items;` 展开按词法顺序收集，控制流块继承收集器而不跨越函数调用或赋值。宿主可将构造器标记为 `must_use_result` 以在丢弃返回值时报告 `ASS016`。

```aside
fn panel(title, children = []) {
    column(gap: 12) {
        text(title);
        ...children;
    }
}
```

`bind(target.prop)` 生成指向可观察模型或宿主属性的可读写 `PropertyRef`；`unbind(ref)` 断开连接并返回当前值。可观察表在增删与代次更替中保持现存字段插入序及身份稳定。

`derive(|| expr)` 创建只读 `DerivedBinding`，在 `NoWait` 且无外部副作用（仅允许 `DerivedSafe` 原生函数）的上下文中惰性追踪可观察读取，上游变化时自动重算并在同批次提交前同步到宿主投影。循环依赖、非法绑定与退休来源均报明确错误。

## 11. Task、Awaitable 与取消

普通函数在可恢复的 `Task` 调用栈上执行，可 `await` 任意宿主 `Awaitable`（不可等待值报 `NotAwaitable`）。即使对象已完成，`await` 仍跨越一次调度边界；完成结果按登记顺序交付，生产者故障在 `await` 处包装并保留 `AwaitedFault` 因果链与双端调用栈。

宿主将 Awaitable 绑定到带 `WAIT` 标记的单参原生函数；取消任务或撤销所有者硬停止内部任务并跳过脚本 `finally`，宿主幂等释放订阅与原生资源。宿主也可建立作用域取消屏障（仅撤销内部区域并在外层边界交付 `ScopeCancelled` 而不杀死外层任务）。

## 12. 迭代与生成器

`for` 迭代数组、元组、整数区间与生成器，并支持索引绑定（`for index, item in values`）。

`gen fn` 返回生成器，正文自首次 `next()` 起运行，依次产出 `(false, yielded)`、终态 `(true, final_value)` 及后续 `(true, null)`。`close()` 执行已进入的 `finally` 并关闭生成器。生成器在调用方预算与 `NoWait` 限制内运行，状态受 GC 与快照管理。

## 13. 异常、退出与资源

`try { ... } catch err { ... } finally { ... }` 在正常退出、`return`、`break`、`continue` 或异常时先执行 `finally`。`finally` 运行于 `NoWait` 且禁止 `return` 或跳出边界；`finally` 内抛出的异常替代原挂起退出并保留原退出作为原因。

`throw;` 在 `catch` 中重抛当前故障并保留原栈与身份；`throw value;` 创建新故障并关联当前活动 catch。GC 不运行脚本析构函数，外部资源依赖显式所有者与幂等关闭句柄。宿主可通过 `finish_host_callback` 干净结束活跃回调区域。

同步宿主重入（默认值、模块初始化、构造器、`derive`、`finally`、`children`）在有界 `invoke_sync` 限额与 `NoWait` 下执行。

## 14. VM 与可恢复宿主调用

`Value` 采用 16 字节带标签表示，内联保存 64 位 `int`、`float` 与代际对象句柄，向字节码和快照隐藏内部内存布局。

`Vm::run_slice` 按指令、工作量、分配与时限额度推进，返回 `Returned`、`BudgetYield`、`HostCall`、`Waiting`、`Fault` 或 `ResourceBlocked`。宿主调用收到借用票据后可响应：
- `Ready(value)` — 立即发布返回值。
- `Pending(wait)` — 挂起任务栈等待外部完成（不保留 Rust 调用栈帧）。
- `CallScript` — 在同一任务内压入继承效果与等待限制的脚本回调，并以 `ScriptExit::Returned` 或 `ScriptExit::Fault` 恢复原生续体。
- `Continue` — 不阻塞外部等待，让出到下一预算切片继续原生状态机。
- `Error` / `ForwardFault` — 抛出或转发故障。

可信纯原生函数可注册为直接在 VM 切片内运行的只读叶计算；无参标准派生表达式可在同批预算下同步提交。

## 15. 宿主 ABI、属性与标准库

宿主通过注册原生函数、可观察属性、名义类型与 `Awaitable` 契约接入；Rust 宏（`#[native]`、`#[aside(rest)]`、`#[aside(context)]`、`#[derive(Properties)]`）、`bind_native`/`bind_callable` 与 `HostPropertyValidator` 详见 [宿主 SDK](aside-host.zh.md)。

宿主对象支持同步属性验证器（`HostPropertyValidator`），在提交前只读检查候选更新而不调用脚本或产生副作用；校验失败转化为可捕获语言错误并保留旧值。访问已退休宿主对象报 `InvalidState`。

宿主资源值声明恢复契约（`Serializable`、`Rebuildable`、`InterruptedOnRestore` 或 `Unsupported`），以在快照恢复时重建或明确拒绝句柄。标准库实现见 [aside-std](../crates/aside-std/src/lib.rs)。

## 16. 预算、回收与分片算法

执行预算计量指令、容器操作、哈希/比较、复制字节、GC 边与堆字节数。长操作（字符串处理、排序、容器批量编辑、元组比较与哈希、展开）分片推进，并在原子提交前检查并发修改（`ConcurrentModification`）。

堆采用增量三色标记清扫回收器，配合代际句柄、插入写屏障、显式根句柄与连续 `RootRange` 扫描，以及有界弱引用和清扫队列。宿主通过 `VmLimits`（`HeapLimits`、`max_tasks`、帧槽容量）约束工作集。

## 17. 快照、恢复与版本

Aside 支持两类互补的持久化边界：
1. **跨版本逻辑恢复（`std::resume`）**：`std::resume::root`、`state`、`flow` 与 `point` 生成版本 1 的 `ResumeTable`，将稳定流程、恢复点与状态键映射到当前代码。编译结果携带与该不可变程序配套的已核验恢复表。加载已编码的恢复表时对照程序重新核验契约，以在不重放前置副作用的前提下接回业务状态。
2. **精确 VM 执行快照（格式 v1）**：在工作量与字节预算内将强可达对象图、调用帧、cell、弱引用（仅当目标强可达）、挂起等待与代码版本捕获到独立存储；恢复时验证匹配的代码与 ABI 版本并更新 `SessionEpoch`。

不可变字符串常量（`Utf8` 或经 `VerifiedProgram::bind_text_pool` 绑定的外置 `Text{offset, len}`）与已验证代码在会话间共享只读存储，同时仍计入各 VM 容量账本。

## 18. 编译程序包、构建与工具

`aside-compiler` 将多文件工程降级为带格式/语言/ABI 版本、常量、符号、模块、函数、源码映射与能力的版本化字节码包。准入前验证所有索引、跳转、寄存器、区域、签名、默认值与宿主能力。

扁平表达式与后缀链使用显式工作列表与有界递归深度，避免深层组件溢出宿主栈。无损语法树（`aside-syntax`）同时驱动幂等 4 空格/100 列格式化器与 `aside-lsp`（基于未保存缓冲区的诊断、语义着色、悬停、补全、签名帮助、大纲、快速修复、定义跳转与查找引用）。诊断输出稳定错误码、UTF-8 字节范围、展示行列与调用栈，不泄露内部地址。

## 19. 字节码与执行器契约

二进制编码、指令集与 32 KiB 压缩执行页规范见 [Aside 字节码格式](../crates/aside-vm/src/bytecode/FORMAT.zh.md)。编译器与执行器共用的核心语义契约包括：
- **参数默认值与共享 Cell**：被后续默认表达式读取或存在可变捕获的参数分配共享 `Cell`，并在 `VerifiedProgram` 前缀布局中校验；常量默认值直接加载而无需额外调用帧。
- **连续 `FrameSlots` 与 `RootRange`**：热寄存器位于可复用的 `base + Reg` 连续窗口，配合独立未初始化位图与在安全点受写屏障维护的代际 `RootRangeToken`。
- **有效上下文累计**：函数上下文（`Ordinary`、`NoWait`、`Init`、`Derived`）沿调用链和 `CallScript` 边界单调收紧。
- **展开与求值顺序**：实参和集合展开在源码位置浅捕获后再绑定签名；`finally` 区域禁止跳入跳出并在 `NoWait` 中执行清理。

## 20. 故障记录与生命周期

运行时故障生成可追踪的 `ErrorEnvelope` 因果图（通过 `std::core::error_info()` 获取 `FaultInfo`，见 [core.rs](../crates/aside-std/src/core.rs)），保留原抛值、稳定错误码、故障起点、分chunk调用栈及带种类因果边（`CaughtFault`、`ExplicitCause`、`AwaitedFault`、`ReplacedExit`）。

调用栈捕获在任务预算内分片完成（`FaultBuild`）；若硬容量不足以构造完整故障，`run_slice` 返回 `ResourceBlocked` 并保留执行状态以便宿主回收内存或取消任务。原生帧在回调与续体间持有有界故障槽，宿主可通过 `Vm::respond_language_error` 为 `core.Error` 附加结构化详情。完整故障图、未领取交付与活动 catch 记录均随快照保留。

## 21. 宿主集成

宿主通过 [宿主 SDK](aside-host.zh.md) 注册函数、可观察属性与 `Awaitable` 句柄，独立提供平台资源与运行循环。Reel 的舞台、对白、媒体与检查点契约见 [引擎架构](engine-architecture.zh.md)。

## 参考

- [slotmap 键契约](https://docs.rs/slotmap/1.1.1/slotmap/struct.KeyData.html)
- [增量回收参考](https://github.com/kyren/gc-arena)

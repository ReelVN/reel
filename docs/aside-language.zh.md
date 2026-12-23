# Aside 语言与虚拟机规范

[English](aside-language.md) · [文档目录](README.zh.md) · [引擎架构](engine-architecture.zh.md) · [Rust 宿主接口](aside-host.md) · [Aside 创作指南](https://reelvn.com/zh/docs/aside-basics)

## 目录

- [1. 范围与实现](#1-范围与实现)
- [2. 语法与求值顺序](#2-语法与求值顺序)
- [3. 值、绑定、相等性与数值](#3-值绑定相等性与数值)
- [4. 对象、集合与键](#4-对象集合与键)
- [5. Tuple 值语义](#5-tuple-值语义)
- [6. Unicode 文本与字节序列](#6-unicode-文本与字节序列)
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

Aside 是用 Rust 实现的动态嵌入式语言（源码扩展名 `.aside`），独立于 Reel 的窗口、媒体与舞台库。入口见 [aside-compiler](../crates/aside-compiler/src/lib.rs) 与 [aside-vm](../crates/aside-vm/src/lib.rs)。

Aside 将动态值与可选类型注解结合，提供函数、类、模块、异常、集合、可观察绑定、宿主等待与执行快照。脚本堆在单线程内协作运行；线程之间传递拥有所有权的数据与稳定身份。

词法语法分析、语义分析、IR、字节码与 VM 共用同一执行模型：
- 宿主可通过共享数组 `AnalysisOptions.hosts` 注入全局名称（默认为空），作者声明、局部绑定与 `use` 导入优先覆盖。
- `HostEnvironment` 提供宿主声明的模块，以及注册类型的全部可见成员、调用签名和等待结果。编译器和语言服务器使用同一套查询。访问封闭类型中未声明的成员会报错。只有当宿主认识参与比较的两个类型时，才能据其继承关系判定类型不匹配。否则以运行时检查为准。
- 宿主模块可声明编译期标量常量；若普通 `if` 条件由常量、字面量、相等比较和布尔运算静态决定，编译器检查两侧语义后仅发射选中分支。
- 从文件加载项目的宿主按导入一并准备模块，保留整理后的模块并在读取下一源码文件前释放语法树。

## 2. 语法与求值顺序

- **函数与闭包**：普通函数用 `fn`（可 `await`），生成器用 `gen fn`。闭包写作 `|x| expr` 或 `|| { stmts }`。绑定用 `let` / `let mut`，导入用 `use`。
- **块与语句**：代码块无末尾分号时求值为尾表达式，否则为 `null`。`return`、`break`、`continue`、`throw` 须带分号。
- **尾随子节点**：无普通实参时，`component { ... }` 等价于 `component() { ... }`，适用于命名函数、局部函数值与成员/索引调用。`if`、`while`、`for`、`match` 条件头与 `class` 基类保留外层花括号给控制流（在这些位置传尾随子节点需加括号）。独立的尾随子节点语句可省略分号并在换行处结束（链式调用除外）；其余调用、绑定与赋值以分号结尾。

下面的函数用尾表达式返回结果。省略第二个参数时，`add(2)` 返回 `3`。

```aside
fn add(a: int, b: int = 1) -> int { a + b }

fn main() -> int {
    let start = 2;
    add(start)
}
```

- **词法规则**：源码、标识符、注释与字符串采用 UTF-8（标识符遵循固定 Unicode XID 与 `_`）。注释支持 `//` 与可嵌套 `/* ... */`。字符串支持 `\\`、`\"`、`\n`、`\r`、`\t`、`\0`、`\u{hex}`、原始串 `r"..."`、插值 `f"...{expr}..."`（`{{`/`}}` 转义）及多行 `"""..."""`。
- **容器与歧义消解**：数组 `[a, b]`，字典 `{name: "Mio", [key]: value}`（支持 `{width, height}` 简写与 `{...base, k: v}` 展开），元组 `(a, b)`。在块内语句位置或紧跟闭包参数时，`{name:`、`{name,`、`{"key":`、`{[expr]:`、`{...` 可引入对象字面量；闭包以展开语句开头且外层花括号内带分号时按代码块解析。`|| {name: "Mio"}` 返回对象，空对象写 `({})`（`{}` 为空块）。`match` 分支外层花括号表示代码块；闭包参数内的联合类型须加括号（`|x: (A|null)| body`）。
- **控制流**：`if/else`（作表达式时须带 `else`）、`while`、`for pattern in values`、`loop` 与带标签循环（`label: while ...`、`break label;`）。`for` 每轮迭代创建独立绑定。`a..b`（左闭右开）与 `a..=b`（闭区间）生成步长为 `1` 的惰性整数 `Range` 迭代器。
- **求值顺序**：表达式从左到右求值一次。赋值先保存目标容器与键再求值右侧。链式赋值 `a = b = value;` 是语句，从左到右解析目标、求值一次 `value` 后由内向外写入。除非宿主声明事务语义，出错前的副作用保持有效。
- **文档注释**：声明上方连续 `///` 提供英文 Markdown 文档，供编辑器查询与 `aside` 示例验证，见 [宿主 SDK](aside-host.md)。

## 3. 值、绑定、相等性与数值

- **值类型**：`null`、`bool`、64 位有符号 `int`、64 位 IEEE `float`、不可变 UTF-8 `string`、`Bytes`（`.len()`、零基索引 `bytes[i]` 返回 `0..=255`）、tuple、array、`dict`、class、instance、闭包、弱引用与已注册宿主值。
- **可变性**：`let` 固定绑定但允许修改引用对象；`let mut` 与 `mut` 参数允许重绑。可变捕获在闭包间共享同一个 cell，不可变捕获可按值存储。读取未初始化名称报错。

```aside
let state = {score: 0};
state.score = 1;
let mut count = 0;
let next = || { count += 1; count };
```

- **判等**：标量按值比较；可变对象、实例与闭包按身份比较；tuple 递归比较。布尔值与数值分开比较。`int`/`float` 混合比较精确无舍入；`+0.0`、`-0.0` 与 `0` 相等；`NaN != NaN`。
- **逻辑与窄化**：条件、`!`、`&&`、`||` 仅接受 `bool`。`&&`、`||`、`??` 短路求值；可选链（`?.`、`?[...]`、`?(...)`）遇 `null` 短路至外层括号。`is`、`== null`、`!= null` 对不可重绑局部量与参数在分支、`&&`/`||` 后续操作数及分支内闭包中收窄类型。
- **算术与位运算**：整数 `+`、`-`、`*`、取负与 `/` 溢出报错（含 `MIN / -1`），`/` 向零截断，`%` 取截断余数。混合运算提升为 `float`，除零报错。`+` 接受两数或两串。位运算（`<<`、算术 `>>`、`&`、`^`、`|`）按 64 位二进制补码计算，移位计数在 `0..=63`。
- **优先级**（高到低）：后缀（`.`、`[]`、`()`）、前缀（`await`、`!`、`~`、`+`、`-`）、`* / %`、`+ -`、`<< >>`、`&`、`^`、`|`、比较与 `is`、`== !=`、`&&`、`||`、`??`、`.. / ..=`、赋值（`??` 与赋值右结合；连写比较或区间需括号）。
- **契约与宿主类型**：tuple 与联合契约在有界栈与工作额度内原子校验。名义宿主类型参与注解与 `is`（检查自身及声明基类）。`Binding`（`bind`/`derive`）保留读写权限，`value_of(input)` 读取 `Binding` 或原样返回普通值。
- **标准库**：数学、格式化、随机、时间与曲线工具见 [aside-std](../crates/aside-std/src/lib.rs)。

## 4. 对象、集合与键

容器字面量（`[...]`、`(...)`、`{...}`）中的元素、键和值从左到右各求值一次。字典中重复的键保留首次插入的位置，取最后一次写入的值。

- **`array`**：可变有序序列（`len`、`append`、`extend`、`insert`、`remove`、`pop`、`clear`、`slice`、`find`、`contains`、`first_where`、`index_where`、`any`、`all`、`count`、`map`、`filter`、`reverse`、`top`、`swap` 及稳定 `sort`）。`array<T>` 在构造及所有写入路径（含经由 `array`/`any` 别名）强制检查元素契约；`[...items]`、`slice` 与 `filter` 按规范传递或保留契约。
- **`dict`** 是保留插入顺序的可变映射。点访问 `d.name` 读取字符串键 `d["name"]`。自有键优先于内建方法。结构记录（如 `{x: int, opt?: string}`）描述字典的字段。支持 `has_own`、`get(key, default: null)`、`get_or_insert_with(key, factory)`、`remove`、`keys`、`values`、`entries` 与 `clear`。单键读取跨切片校验结构版本，批量复制与展开校验完整内容版本。
- **可哈希键**：`null`、`bool`、`int`、非 NaN `float`、`string`、`Bytes` 及元素全可哈希的 tuple（相等的整数与浮点哈希一致）；不可哈希键报错并指出元素路径。
- **共享操作规则**：
  - 数组与 tuple 上的 `slice(range)` 使用非负合法索引并共享元素引用。
  - 批量编辑（`insert`、`remove`、`resize`、`reverse`、`extend`、`clear`、`sort`）在 VM 预算下准备私有副本并原子提交（并发写入报 `ConcurrentModification`）。
  - `map` 与 `filter` 在 `NoWait` 下按预算分片执行回调，返回新的 `array`。源容器并发变化时报告 `ConcurrentModification`。
  - 完整签名与英文 `///` 文档见 [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs)。

## 5. Tuple 值语义

`(a, b)` 为二元组，`(a,)` 为单元素元组，`()` 为空元组（区别于 `null`），`(a)` 为分组括号。Tuple 浅层不可变并共享内部引用，支持 `[i]`、`.len()`、`.slice(range)`、`find`/`contains`/`first_where`/`index_where`/`any`/`all`/`count`、迭代、解构（`let (a, b) = pair`）及位置展开（`f(...pair)`）。结构注解 `(int, string)` 检查精确元数与元素类型。

## 6. Unicode 文本与字节序列

`string` 保存不可变的 UTF-8 文本。比较和查找直接使用原始内容，不做 Unicode 规范化。`Bytes` 保存字节序列，可以包含任意二进制数据。宿主声明中的 `Bytes` 参数和返回值在编译检查与编辑器提示中保留该类型。

| 操作 | 单位与边界 |
| --- | --- |
| `byte_len`、`slice_bytes` | 按 UTF-8 字节计数。切片两端必须落在 Unicode 标量边界上。 |
| `scalar_count`、`slice_scalars` | 按 Unicode 标量计数。一个可见字符可能由多个标量组成。 |
| 字符串的 `find` | 返回首次匹配的标量索引，从 0 开始。找不到时返回 `null`。 |
| `bytes.len()`、`bytes[i]` | 按字节计数。索引从 0 开始，读取结果为 `0..=255` 的整数。 |

字符串切片越界或切开一个 UTF-8 编码的标量时会产生 `OutOfBounds`。`split` 保留空字段，分隔符为空时按标量边界切分。查找、拆分、替换和拼接都在 VM 的预算内分片执行。完整方法说明见 [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs)。

## 7. 模式与分支

- `match` 求值一次输入并按源码顺序测试分支（`_`、字面量、名称、`(a, b)`、`{field, ..}`、`pattern is Type`、`left | right` 与 `NoWait` 守卫 `if guard`）；`if let` 共用同一匹配器。
- 模块级 `enum`（`pub enum`）声明有限变体与可选具名载荷（`Menu.Back`、`Menu.Load(slot: int)`）。匹配已知枚举须无守卫穷尽覆盖。变体持久键由模块名、枚举名、变体名及具名载荷字段构成。
- 解构（`let (a, b) = ...`、`let {x, y} = ...` 与 `for` 绑定）先校验形态并读取字段再建立绑定。

## 8. 函数、调用与类

- **实参与展开**要求位置实参在具名实参之前。若唯一一次展开位于末尾，且字典字面量的键都是互不重复的标识符，与其他实参和尾随子节点块不冲突，并满足已知签名，就可以直接作为具名实参。其他展开在源码出现处浅捕获条目。各值按顺序求值后再绑定，因展开导致的绑定错误仍可捕获。默认值在每次调用时按参数顺序在 `NoWait` 中求值，可读取前序参数，不能用 `return` 退出调用者。`fn f(a, ...rest)` 将多余的位置实参收入新数组。
- **局部函数**：块内局部 `fn` 支持互相递归。
- **类**：`class Child: Parent { ... }` 或匿名 `class { ... }` 支持单继承（无环）、`let` / `let mut` 字段、`fn init(self, ...)` 构造器（至多一次 `super.init(...)`）、`super.method`、`static` 成员与字符串索引（`obj[name]`）。实例维护 `Constructing`、`Ready`、`Failed` 状态。读取方法返回绑定接收者的闭包。

## 9. 模块、类型与反射

- **导入**：支持分组（`use a::{b, c}`）、命名空间（`use ui::dialogue`）、通配（`use a::*`，禁止覆盖已有名称）、别名（`as`）与重导出（`pub use`）。模块初始化按强连通分量拓扑序在 `NoWait` 中执行，循环读取未初始化绑定报 `ModuleInitializationCycle`。
- 宿主分别解析每个候选模块，只替换一次最长匹配的路径前缀。`use a::{b}` 只请求 `a` 导出的 `b`，`use a::b::*` 只请求模块 `a::b`。不带分组的 `use a::b` 检查两种候选，同时命中时报歧义。除非用 `as` 改名，本地绑定保留源码中的名称。重导出和命名空间成员访问沿用已解析的身份。
- **类型注解**：支持 `any`、基础类型、类、已注册宿主类型、联合（`T | null`）、元组、函数类型（`fn(T, U) -> R`）、结构记录（`{x: int, opt?: string}`）、`type` 别名与字符串字面量联合（`"back" | "title"`）。直接传入已知单个可调用上下文的 lambda 可推断参数与返回类型。
- **静态检查**：数组、元组、字符串、类及封闭宿主类型在编译期检查缺失成员（`dict` 与 `any` 在运行时解析）。效果限制（`NoWait`、`Init`、`Derived`）及无效 `await` 在调用点报错。

## 10. 尾随子节点与可观察绑定

尾随 `{ ... }` 块提供立即求值的 `children` 数组参数；产生宿主子节点值的独立表达式语句（跳过 `null`）与 `...items;` 展开按词法顺序在当前收集器作用域内收集。标记为 `must_use_result` 的构造器丢弃返回值时报告 `ASS016`。

```aside
fn panel(title, children = []) {
    column(gap: 12) {
        text(title);
        ...children;
    }
}
```

- `bind(target.prop)` 创建可读写 `PropertyRef`；`unbind(ref)` 断开并返回当前值。可观察字典在增删中保持现存字段插入序与身份稳定。
- 给 `bind` 指定 `scale` 或 `offset` 会创建只读数值引用。两个系数只在创建时求值。每次读取都返回源值乘以比例再加上偏移量的有限浮点数。VM 会先校验所有关联结果，再一起提交写入。
- `derive(|| expr)` 创建只读 `DerivedBinding`，在 `NoWait` 且无副作用（仅 `DerivedSafe` 原生函数）上下文中惰性追踪观测读取，上游变化时重算并在提交宿主投影前完成同批嵌套派生。循环依赖、非法绑定与退休来源均报错。

## 11. Task、Awaitable 与取消

- 普通函数在可恢复的 `Task` 栈上执行，可 `await` 任意宿主 `Awaitable`（否则报 `NotAwaitable`）。即使对象已完成，`await` 仍跨越一次调度边界；完成按登记顺序交付，生产者故障在 `await` 处以 `AwaitedFault` 链接双端调用栈。
- 宿主将 Awaitable 绑定到单参数的 `WAIT` 原生函数。强制取消会跳过被取消调用帧中的脚本 `finally` 块。宿主负责释放所持资源，并应能安全处理重复的清理请求。
- 宿主也可以只结束回调内部的调用帧。`Vm::finish_host_callback` 将指定值交回原生续体，`Vm::cancel_host_callback` 则通知原生续体回调已取消。外层调用如何处理这次取消由宿主决定。

## 12. 迭代与生成器

`for` 迭代数组、元组、整数区间与生成器，支持索引绑定（`for index, item in values`）。

`gen fn` 返回生成器，正文自首次 `next()` 起运行，依次产出 `(false, yielded)`、终态 `(true, final_value)` 及后续 `(true, null)`。`close()` 运行已进入的 `finally` 并关闭生成器。生成器在调用方预算与 `NoWait` 内运行，状态受 GC 与快照管理。

## 13. 异常、退出与资源

- `try { ... } catch err { ... } finally { ... }` 在正常退出、`return`、`break`、`continue` 或异常时运行 `finally`。`finally` 运行于 `NoWait` 且禁止 `return` 或跳出边界；`finally` 内异常替换挂起退出并保留原退出作为原因。
- `throw;` 重抛活动 catch 保留原栈与身份；`throw value;` 创建新故障并关联活动 catch。GC 不运行脚本析构函数，外部资源依赖显式所有者与幂等关闭句柄。宿主可通过 `finish_host_callback` 结束活跃回调区域。
- 参数默认值、模块初始化、构造器、`derive`、`finally` 和尾随 `children` 块都禁止等待。即使有 `NoWait` 限制，VM 仍可在切片预算耗尽时让出执行权。

## 14. VM 与可恢复宿主调用

`Value` 采用 16 字节带标签表示，内联保存 64 位 `int`、`float` 与代际对象句柄。

`Vm::run_slice` 按指令、工作量、分配与时限额度推进，返回 `Returned`、`BudgetYield`、`HostCall`、`Waiting`、`Fault` 或 `ResourceBlocked`。`ResourceBlocked::progressed` 记录该任务在本分片中受阻前是否已完成其他步骤。受阻步骤本身也可能消耗额度，这部分消耗不计作进展。由宿主决定回收内存或取消任务。

收到 `HostCall` 时，宿主将其中的 `HostTicket` 和下列响应之一传给 `Vm::respond`。

- `Ready(value)` — 立即发布返回值。
- `Pending(wait)` — 挂起任务栈等待外部完成。
- `CallScript` — 在同一任务内执行脚本回调，继承当前的效果与等待限制。原生续体会收到 `NativeInput::CallbackReturned`、`NativeInput::CallbackFault` 或 `NativeInput::CallbackCancelled`。
- `Continue` — 保存原生续体，并以 `NativeInput::Continue` 恢复执行。
- `Error` / `ForwardFault` — 抛出或转发故障。

宿主持有效票据访问堆时，可以直接借用调用帧中已受根保护的参数。绑定后的参数包含默认值。显式传入的参数保留 `null`，省略默认值和已绑定的接收者。宿主在响应或恢复执行前结束借用。

可信纯原生函数可注册为直接在 VM 切片内运行的只读叶计算；无参标准派生表达式可在同批预算下同步提交。

## 15. 宿主 ABI、属性与标准库

原生函数的参数顺序属于宿主 ABI。调整顺序时，宿主更新对应函数的 ABI 版本，作者用配套的宿主重新编译脚本。具名参数按当前声明绑定。

宿主通过注册原生函数、可观察属性、名义类型与 `Awaitable` 契约接入；Rust 宏（`#[native]`、`#[aside(rest)]`、`#[aside(context)]`、`#[derive(Properties)]`）、`bind_native`/`bind_callable` 与 `HostPropertyValidator` 详见 [宿主 SDK](aside-host.md)。

- `HostPropertyValidator` 在提交前同步验证候选更新；校验失败转化为可捕获语言错误并保留旧值。访问已退休宿主对象报 `InvalidState`。
- 宿主只需传入已持根的属性写入计划，就能查询下一步的开销。准备工作可以分片执行，提交时一次发布所有通过校验的改动。
- 使用 VM 快照时，宿主需要在 `SnapshotRegistry` 中注册属性校验器。快照按声明的名称和版本标识校验器，恢复时须有匹配的注册项。标准库见 [aside-std](../crates/aside-std/src/lib.rs)。

## 16. 预算、回收与分片算法

编译器将剩余内存预算交给字节码校验器。若校验因编译器收紧的内存上限而中止，代码生成阶段报告 `Limit`。若触及字节码包自身的限额，则报告 `Bytecode`。

执行预算计量指令、容器操作、哈希/比较、复制字节、GC 边与堆字节数。长操作（字符串处理、排序、批量编辑、元组比较/哈希、展开）分片推进并在原子提交前检查 `ConcurrentModification`。

堆采用增量三色标记清扫回收器，配合代际句柄、插入写屏障、显式根句柄、连续 `RootRange` 扫描及有界弱引用与清扫队列。宿主通过 `VmLimits`（`HeapLimits`、`max_tasks`、帧槽容量）配置限额。

## 17. 快照、恢复与版本

Aside 支持两类持久化边界：
1. **跨版本逻辑恢复（`std::resume`）**：`std::resume::root`、`state`、`flow` 与 `point` 生成版本 1 的 `ResumeTable`，将稳定键映射到当前代码并在程序准入时核验，以在代码更新后接回业务状态。捕获游标将稳定键交给存档中的 `ContinuationDescriptor`。解析该描述符得到的 `VerifiedResumePlan` 中，调用帧索引仅对核验时的程序有效。
2. **精确 VM 执行快照（格式 v3）** 为每个任务槽保存一份记录，包含任务身份、归属、挂起等待与取消进度。捕获在工作量与字节预算内保留调用帧、cell、强可达对象及指向这些对象的弱引用。恢复要求代码、ABI、`VmLimits::max_continuation_values` 和 `VmLimits::max_arguments` 匹配。这两项限额决定回调实参和错误根的位置。其他限额按恢复时的配置独立生效。恢复时会校验回调边界并分配新的 `SessionEpoch`。VM 拒绝 v1 和 v2 快照。本次格式变更不影响 ASB、`REELCHK2` 剧情存档和逻辑恢复所用的 `ResumeTable`。

不可变字符串常量（`Utf8` 或经 `VerifiedProgram::bind_text_pool` 绑定的 `Text{offset, len}`）与已验证代码在会话间共享只读存储，并计入各 VM 容量账本。

## 18. 编译程序包、构建与工具

`aside-compiler` 将多文件项目编译成带版本信息的字节码包（含格式、语言和 ABI 版本、常量、符号、模块、函数、源码映射与能力），加载前校验全部索引、跳转、寄存器、区域、签名、默认值与能力。

扁平表达式与后缀链使用显式工作列表，并限制递归深度。格式化器与 `aside-lsp` 共用无损语法树（`aside-syntax`）。

- 编译器与编辑器共用语义分析。只有严格分析在预算内完成且没有诊断时，模块才能进入字节码生成阶段。源码出错后，编辑器仍可查询已分析的部分。编辑器直接借用各缓冲区的无损语法树进行项目分析，并按同一棵树统计源码字节数。
- 格式化器使用四个空格缩进，目标行宽为 100 列。多行数组的最后一项带逗号时，格式化后每项独占一行。
- `aside-lsp` 可基于尚未保存的编辑内容提供诊断、语义着色、悬停提示、补全、签名帮助、大纲、快速修复、定义跳转与查找引用。
- 编译器诊断使用稳定的错误码和 UTF-8 字节范围。未知命名参数的诊断指向参数名，类型不匹配的诊断指向传入的值。只有一个尚未传入的参数明确匹配时，编辑器可建议更正拼写。

## 19. 字节码与执行器契约

原生注册项与可调用函数使用各自的程序内编号。没有对应函数条目的注册项仍可直接调用。验证后的程序按函数表顺序，为每个注册项索引第一个引用它的函数。

宿主可以注册多于程序声明的原生函数。`aside_host::runtime_support` 按程序逐一从可信宿主契约中解析声明的符号与 ABI 版本，包括仅供隐式方法使用的条目。生成的 `RuntimeSupport.natives` 按 `NativeId` 排列，与程序中的注册项一一对应。VM 在执行前独立复核每项的身份、签名和所需能力。

二进制编码、指令集与 32 KiB 压缩执行页规范见 [Aside 字节码格式](../crates/aside-vm/src/bytecode/FORMAT.md)。核心编译器/执行器契约：
- **参数默认值与共享 Cell**：被后续默认表达式读取或存在可变捕获的参数分配共享 `Cell`，由 `VerifiedProgram` 前缀校验；常量默认值直接加载。
- **连续 `FrameSlots` 与 `RootRange`**：热寄存器位于可复用的 `base + Reg` 连续窗口，配合未初始化位图与在安全点受写屏障维护的代际 `RootRangeToken`。
- **有效上下文累计**：函数上下文（`Ordinary`、`NoWait`、`Init`、`Derived`）沿调用链和 `CallScript` 边界单调收紧。
- **展开与求值顺序**：实参和集合展开在源码位置浅捕获后再绑定签名；`finally` 区域禁止跳入跳出并在 `NoWait` 中执行。

## 20. 故障记录与生命周期

运行时故障生成可追踪的 `ErrorEnvelope` 因果图（通过 `std::core::error_info()` 获取 `FaultInfo`，见 [core.rs](../crates/aside-std/src/core.rs)），保留原抛值、稳定错误码、故障起点、分 chunk 调用栈与带种类因果边（`CaughtFault`、`ExplicitCause`、`AwaitedFault`、`ReplacedExit`）。

调用栈捕获在任务预算内分片完成（`FaultBuild`）；若硬容量不足以构造完整故障，`run_slice` 返回 `ResourceBlocked` 并保留执行状态以便宿主回收内存或取消。原生帧在回调间持有有界故障槽，宿主可通过 `Vm::respond_language_error` 为 `core.Error` 附加详情。故障图、未领取交付与活动 catch 记录均随快照保留。

## 21. 宿主集成

宿主通过 [宿主 SDK](aside-host.md) 注册函数、可观察属性与 `Awaitable` 句柄，独立提供平台资源与运行循环。Reel 的舞台、对白、媒体与检查点契约见 [引擎架构](engine-architecture.zh.md)。

`object.method` 和 `object["method"]` 都先查找对象自身的字段，再查找类型共享的只读宿主方法。将方法取作值时会绑定接收者。若回调要求同一个函数对象，请保留取出的值。VM 只弱缓存绑定，缓存淘汰或恢复快照后再次读取可能得到另一个函数对象。持有绑定会让接收者保持可达，但宿主仍可令底层资源失效。

## 参考

- [slotmap 键契约](https://docs.rs/slotmap/1.1.1/slotmap/struct.KeyData.html)
- [增量回收参考](https://github.com/kyren/gc-arena)

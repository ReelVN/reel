# Aside 语言与虚拟机参考

[English](aside-language.md) · [文档首页](README.zh.md) · [引擎架构](engine-architecture.zh.md) · [宿主 SDK](aside-host.md) · [Aside 创作指南](https://reelvn.com/zh/docs/aside-basics)

Aside 是一门用安全 Rust（`#![forbid(unsafe_code)]`）实现的动态嵌入式脚本语言，完全独立于 Reel 的窗口、GPU 与媒体模块。

## 1. 语法与求值

- **函数与闭包**：`fn` 声明可 `await` 的普通函数，`gen fn` 声明生成器，`|x| expr` 与 `|| { ... }` 创建闭包。代码块求值为末尾无分号表达式（带分号则为 `null`）。
- **绑定与导入**：`let` / `let mut` 声明局部变量（`let` 限制重绑定，不限制修改所引对象）；`use` 导入模块项、命名空间、通配符或别名。
- **尾随子节点**：`widget(props) { child1; ...list; }` 构造即时求值的 `children` 数组参数，让 UI 组件树与控制流自然组合。
- **控制流**：`if`/`else`、`while`、`for pattern in values`、`loop`、带标签 `break`/`continue`、`match` / `if let`（已知 `enum` 要求穷尽），以及惰性整数区间 `a..b` / `a..=b`。
- **求值顺序**：严格从左到右；赋值先求值目标容器与键再求值右侧。`&&`、`||`、`??` 与可选链（`?.`、`?[...]`、`?(...)`）支持短路。
- **字符串与注释**：UTF-8 字符串，支持转义、原始串 `r"..."`、插值 `f"...{expr}..."` 和多行 `"""..."""`；支持 `//` 与可嵌套 `/* ... */` 注释，以及面向编辑器与文档测试的 `///` 注释。

## 2. 值、类型与集合

- **基础类型**：`null`、`bool`、64 位有符号 `int`（溢出与除零报错；`int`/`float` 混合运算提升为 `float`）、64 位 IEEE `float`、不可变 UTF-8 `string` 与 `Bytes`。
- **集合**：
  - `array`（`array<T>`）：可变 O(1) 索引序列，支持切片、查找、`map`、`filter` 与稳定 `sort`。
  - `dict`：可变插入有序哈希表（`d.name` 等价于 `d["name"]`，自身键优先于内置方法）。可哈希键包括标量、字符串、字节与可哈希元组。
  - `tuple`：不可变按值比较序列（`()`、`(a,)`、`(a, b)`）。
- **相等性**：标量与元组按值比较（`0 == -0.0 == 0.0`、`NaN != NaN`）；可变对象、实例与闭包按身份比较。
- **渐进类型标注**：支持 `any`、基础类型、联合类型 `T | null`、字符串字面量联合、元组、结构记录 `{x: int, opt?: string}`、`fn(...) -> R`、`enum`、类与注册宿主类型，并支持 `is` 与 `== null` 类型收窄。

## 3. 函数、类与模块

- **调用**按源码顺序求值实参表达式与展开项（`...items`、`...dict`）。位置实参在具名实参之前，具名实参按名称绑定形参。每次调用都按形参声明顺序求值缺省的默认值。
- **类**：单继承无环继承（`class Child: Parent`）、`let` / `let mut` 字段、`init(self, ...)`、`super` 与 `static` 成员。读取方法会自动绑定接收者。
- **模块**：静态导入按拓扑 SCC 顺序在 `NoWait` 下完成初始化。

## 4. 响应式、任务、生成器与异常

- **响应式**：`bind(target.prop)` 创建实时 `PropertyRef`（可选只读 `scale`/`offset`）；`derive(|| expr)` 在无副作用 `NoWait` 上下文中惰性追踪观测读取。
- **任务与 `await`**：普通函数运行在可恢复任务栈上并可 `await` 宿主 `Awaitable`。`NoWait` 上下文（默认参数、模块初始化、构造器、`derive`、`finally`、尾随子节点）禁止等待。
- **生成器**：`gen fn` 每次 `next()` 返回 `(false, value)`，结束返回 `(true, result)`，`close()` 执行已进入的 `finally`。
- **异常**：`try` / `catch err` / `finally`、`throw value;` 与 `throw;` 重抛，生成携带因果链与源码位置的 `FaultInfo`。

## 5. 虚拟机执行模型

Aside 解释执行经验证的寄存器字节码，不使用 JIT。VM 独立于 Reel，当前仍提供快照和恢复接口。

- **值与堆对象**采用连续存储，覆盖数组、按插入顺序排列的字典条目和自有字节缓冲区。堆配额计入已分配容量和字典索引。删除数组元素时，释放底层内存后才归还额度。扩容失败保留原内容。8 字节 NaN-boxing 值和按形状布局的实例字段是 Reel 2.0 的目标。
- **栈与捕获**　脚本寄存器保存在每个任务的 `Vec<Value>` 栈上。闭包按值捕获或共享存储单元。被捕获的局部变量保留在所属任务栈中，直至槽位复用或帧退出。生成器和共享的默认参数始终使用堆单元。`FrameSlots` 仍保存原生参数、续体和其他根。逻辑栈上限按任务执行，栈的预留容量与堆载荷分开计算。
- **字节码与回收**　v1 每条指令占一个或多个 32 位字，按需加载压缩代码块。当前仍有显式清理指令与写屏障。增量回收器按稳定的任务槽扫描各任务栈，在标记结束前复扫。
- **调度**　`Vm::run_slice` 计量指令数、工作量和分配量。宿主可以用单调时钟提供截止时间。VM 分批检查时钟，因此截止时间是软上限。切片返回 `Returned`、`BudgetYield`、`HostCall`、`Waiting`、`Fault` 或 `ResourceBlocked`。操作因预算不足而暂停时可以报告重试所需额度。
- **释放**　清扫时每块连续载荷一次性释放。`GcBudget.bytes` 不足时载荷仍全额占用配额。需要完成回收的宿主可以在每步前调用 `Heap::gc_budget()`，在下一块待释放载荷超过默认 16 KiB 时按其实际字节数安排预算。

只有经验证只读的形参才能共享调用方的栈顶窗口。实参必须同序按位置传递，且无需展开或转换。开放捕获变量（upvalue）通过任务和栈偏移访问。发生返回、异常退出或取消时，存储单元关闭并保留最后的值。精确 VM 快照格式 4 记录开放捕获，拒绝更早的格式。

后续 v2 目标包括改为带扩展字的紧凑指令，以及删除 `FrameSlots` 和 VM 持久化接口。

## 6. 宿主集成

宿主通过 [aside-host](aside-host.md)（`#[native]`、`#[derive(Properties)]`）注册原生函数、可观察属性、名义类型与 `Awaitable`。`HostCall` 交出 `HostTicket`，宿主以 `Ready`、`Pending`、`CallScript`、`Continue` 或 `Error` 响应；纯叶原生函数直接在 VM 切片内执行。

编译、语义分析、格式化与 `aside-lsp` 共用同一无损语法树（`aside-syntax`）与项目模型。字节码二进制格式见 [Aside 字节码格式](../crates/aside-vm/src/bytecode/FORMAT.md)。

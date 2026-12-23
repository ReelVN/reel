# Reel 引擎文档

[English](README.md) · 简体中文

编写游戏时，可查阅[创作指南](https://reelvn.com/zh/docs/quickstart)、[API 速查](https://reelvn.com/zh/reference)，也可以在[游乐场](https://reelvn.com/playground?lang=zh)试运行脚本。

修改引擎时，先按所涉及的行为找到对应的约定。

| 文档 | 内容 |
| --- | --- |
| [引擎架构](engine-architecture.zh.md) | 模块职责、执行、所有权、输入、呈现和媒体 |
| [Aside 语言与 VM 规范](aside-language.zh.md) | 语法、求值、类型、字节码和恢复 |
| [Rust 宿主接口](aside-host.md) | 函数、属性、类型注册和编辑器文档（英文） |
| [Aside 字节码格式](../crates/aside-vm/src/bytecode/FORMAT.md) | 指令编码、链接和运行时校验（英文） |
| [Aside 性能基准](../crates/aside-std/tests/vm_performance/README.md) | AWFY 负载、VM 微基准和基线对比（英文） |
| [Reel 发行包格式](../crates/reel-package/FORMAT.md) | ASB 节、资源索引和加载（英文） |
| [开发工具](../crates/reel-dev/README.md) | 仓库检查、调试和性能采集（英文） |
| [Web 播放器](../crates/reel-web/README.md) | WebGPU 游戏导出、预览与网页嵌入（英文） |
| [Android 播放器](../crates/reel-android/README.md) | Android 运行库构建、APK 或 App Bundle 导出与签名（英文） |

编辑器的悬停与参数提示读取 Rust 声明旁的英文 `///` 文档。开发约定见 [AGENTS.md](../AGENTS.md)（英文）。

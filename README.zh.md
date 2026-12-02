<p align="center">
  <img src="docs/reel.svg" alt="Reel 标志" width="72" height="72">
</p>

# Reel

[English](README.md) · 简体中文

Reel 是面向视觉小说和 2D 叙事游戏的跨平台引擎，使用内置的 Aside 语言编写对白、演出、界面和嵌入式 2D 游戏。

[创作指南](https://reelvn.com/zh/docs/quickstart) · [API 速查](https://reelvn.com/zh/reference) · [游乐场](https://reelvn.com/playground?lang=zh) · [下载](https://reelvn.com/zh/download)

- 在同一棵舞台树上组合自定义对白、界面、动画和特效。
- 支持竖排文字、振假名注音和内联翻译。
- 将剧情状态存到命名检查点，读档时用当前 UI 代码重建场景。
- 在 Windows、macOS 或 Linux 上开发，导出桌面版、独立 PS Vita 安装包或浏览器预览。

## 开始创作

按[快速开始](https://reelvn.com/zh/docs/quickstart)创建项目并用 `reel dev` 运行。[发行指南](https://reelvn.com/zh/docs/resources-export)介绍资源处理与多平台打包。

## 从源码构建

在仓库根目录使用 [rust-toolchain.toml](rust-toolchain.toml) 锁定的 Rust 工具链构建：

```sh
cargo build --locked --release -p reel-cli --features window
```

这会构建 `reel`、语言服务器 `reel-lsp` 和桌面播放器 `reel-game`。

## 开发引擎

- [引擎文档](docs/README.zh.md) — 架构、Aside 与 Rust 宿主接口
- [开发工具](crates/reel-dev/README.md) — 仓库检查、调试与性能采集（英文）
- [浏览器预览](crates/reel-web/README.md) — WebGPU 播放器构建与嵌入（英文）
- [贡献规则](AGENTS.md)（英文）与[更新历史](CHANGELOG.zh.md)

运行可移植测试：

```sh
cargo test --locked --workspace --all-targets
```

需要本机硬件或工具的测试套件：

| 测试 | 命令 | 需要 |
| --- | --- | --- |
| 图形、桌面窗口和音频 | `cargo test --locked --release --workspace --all-targets --features reel-cli/native-tests,reel-render/profiling -- --test-threads=1` | WGPU 适配器、交互式桌面与默认音频输出 |
| 音视频转换 | `cargo test --locked --release -p reel-cli --features ffmpeg-tests` | `PATH` 中的 `ffmpeg` 和 `ffprobe` |
| Vita 着色器编译 | `cargo test --locked --release -p reel-cli -p reel-render --features reel-cli/vita-shader-tests` | 通过 `REEL_PSP2CGC`、`SCE_PSP2_SDK_DIR` 或 `PATH` 查找 Sony SDK 着色器编译器 |

Reel 自有代码可在 MIT 与 Apache-2.0 中任选一种授权，详见 [LICENSE](LICENSE)。[Reel UI](crates/reel-ui/LICENSE) 采用 Apache-2.0。

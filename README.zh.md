<p align="center">
  <img src="docs/reel.svg" alt="Reel 标志" width="72" height="72">
</p>

# Reel

[English](README.md) · 简体中文

Reel 是面向视觉小说和 2D 叙事游戏的跨平台引擎，使用内置的 Aside 语言编写对白、演出、界面和嵌入式 2D 游戏。

[创作指南](https://reelvn.com/zh/docs/quickstart) · [API 速查](https://reelvn.com/zh/reference) · [游乐场](https://reelvn.com/playground?lang=zh) · [下载](https://reelvn.com/zh/download)

- 在同一棵舞台树上组合自定义对白、界面、动画和特效。
- 支持竖排文字、振假名注音和内联翻译。
- 保存章节进度和选择，读档时用当前 UI 代码重建场景。
- 在 Windows、macOS 或 Linux 上开发，可导出到桌面、PS Vita、Android 和支持 WebGPU 的浏览器。

## 开始创作

按[快速开始](https://reelvn.com/zh/docs/quickstart)安装工具包后，用以下命令创建、检查并试玩一个有两个结局的短故事。

```sh
reel init MyGame
cd MyGame
reel check
reel build --pack
reel run
```

打开 `src/main.aside`，在 `main` 中改写对白和选项，在 `setup` 中调整界面。示例自带 Atkinson Hyperlegible 字体及其许可证。要显示中文等文字，请把覆盖相应字符的字体放到 `resources/fonts/`，并更新 `game.configure` 的字体列表。

修改剧本后依次运行 `reel build` 和 `reel run`。要从其他函数开始，在 `src/main.aside` 顶层定义 `fn demo()`，再用 `reel build --entry main::demo` 构建。修改素材、译表、转换规则或为字体子集补充新字符时，再执行一次 `reel build --pack`。

构建产物位于 `build/<target>/<profile>/game.asb`。在上一级目录可用 `reel check MyGame` 检查工程。使用 `reel export --release` 从 `main::main` 入口构建并分发游戏和资源。各平台的打包要求见[发行指南](https://reelvn.com/zh/docs/resources-export)。

## Web 和 Android

在项目目录运行 `reel export --release -t web`，再用 `reel serve` 本地试玩。发布时把整个 `dist/web/release/` 目录上传到支持 HTTP 字节范围请求的 HTTPS 站点，并关闭 RPK 文件的传输压缩。[Web 播放器](crates/reel-web/README.md) 按需加载并缓存资源。音视频可以边下边播，支持的格式取决于浏览器。

Android 导出需要 JDK 和 Android SDK。在 `distribution.toml` 中设置应用 ID 和标题。下面的 Web 配置可选，用于在同一站点区分不同游戏的存档。

```toml
[web]
id = "org.example.lasttrain"
title = "The Last Train"

[android]
id = "org.example.lasttrain"
title = "The Last Train"
version = "1.0"
version_code = 1
delivery = "auto"
```

运行 `reel export --release -t android`，得到 `dist/android/release/game-unsigned.apk`。工具包自带 ARM64 播放器，安装前需自行签名。如果导出目录里还有 `data/` 文件夹，请随 APK 一起分发。玩家首次启动时选择该文件夹。要通过 Google Play 分发，请在 `[android]` 下设置 `delivery = "play"`，将 `BUNDLETOOL_JAR` 指向 bundletool 的 JAR 文件。导出得到 Android App Bundle，资源包随应用安装。所有方式都直接读取游戏文件。详见 [Android 构建与签名](crates/reel-android/README.md)和 [Web 部署](crates/reel-web/README.md)。

## 从源码构建

在仓库根目录运行以下命令。Rust 版本由 [rust-toolchain.toml](rust-toolchain.toml) 指定。

```sh
cargo build --locked --release -p reel-cli --features window
cargo build --locked --release -p reel-player --bin reel-game --features desktop-release
```

第一条命令构建 `reel` 和语言服务器 `reel-lsp`。第二条单独构建桌面播放器 `reel-game`，无需启用 Aside 编译前端。导出桌面游戏时，请将三个可执行文件放在同一目录。

## 开发引擎

- [引擎文档](docs/README.zh.md) — 架构、Aside 与 Rust 宿主接口
- [开发工具](crates/reel-dev/README.md) — 仓库检查、调试与性能采集（英文）
- [Web 播放器](crates/reel-web/README.md) — WebGPU 播放器构建与嵌入（英文）
- [贡献规则](AGENTS.md)（英文）与[更新历史](CHANGELOG.zh.md)

下列两条命令分别运行工作区的所有测试目标和 Rust 文档示例。

```sh
cargo test --locked --workspace --all-targets
cargo test --locked --workspace --doc
```

以下测试还需要相应的硬件或工具。

| 测试 | 命令 | 需要 |
| --- | --- | --- |
| 图形、桌面窗口和音频 | `cargo test --locked --release --workspace --all-targets --features reel-cli/native-tests -- --test-threads=1` | WGPU 适配器、交互式桌面与默认音频输出 |
| 音视频转换 | `cargo test --locked --release -p reel-cli --features ffmpeg-tests` | `PATH` 中的 `ffmpeg` 和 `ffprobe` |
| Vita 着色器编译 | `cargo test --locked --release -p reel-cli -p reel-render --features reel-cli/vita-shader-tests` | 通过 `REEL_PSP2CGC`、`SCE_PSP2_SDK_DIR` 或 `PATH` 查找 Sony SDK 着色器编译器 |

工作区图形测试会构建导出测试需要的播放器。若单独运行 `cargo test --locked --release -p reel-cli --features native-tests`，请先用上面的命令构建 `reel-game`，两次使用相同的 Cargo 构建配置和目标目录。

Reel 自有代码可在 MIT 与 Apache-2.0 中任选一种授权，详见 [LICENSE](LICENSE)。[Reel UI](crates/reel-ui/LICENSE) 采用 Apache-2.0。

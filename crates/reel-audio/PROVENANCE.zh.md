# Reel 音频库来源

[English](PROVENANCE.md)

实现来自 2026-10-08 从 crates.io 引入的 Kira 0.12.5，源自提交 `74b3ef0fd8bd15f90e3b469208ee741f04374a62` 的 `crates/kira` 目录。保留原有的 MIT 和 Apache-2.0 许可证及源码版权声明。[tesselode/kira](https://github.com/tesselode/kira)

Reel 将代码维护在工作区包 `reel-audio` 中。本地改动包括有界地移交已退出混音的声音、解码器预留与取消检查点、待执行跳转（含 Opus RFC 7845 80 ms 预解码）、同步游标中的暂停/恢复速率渐变状态、块内恒定混音系数、后台批量 PCM 窗口以及与编解码器无关的宿主读取接口。原生设备输出、解码器工厂与 PCM 回收由 `reel-media` 管理。

保留的 Kira 子集提供混音、声音播放控制及共享数据包解码器。Reel 移除了上游流式调度器、时钟、调制器、空间音轨、发送音轨和内置音效。

`tests/fixtures/short-tone.mp3` 是原创合成的 660 Hz 音调，按此 crate 的许可证分发。它的开头预充和尾部填充数据包用于测试零帧解码和文件末尾。用 FFmpeg 9.0 与 libmp3lame 可重建此文件。

```sh
ffmpeg -f lavfi -i "sine=frequency=660:sample_rate=22050:duration=0.08" -ac 2 -c:a libmp3lame -b:a 64k -map_metadata -1 short-tone.mp3
```

使用 `cargo test --locked --offline -p reel-audio --features mp3 mp3_ --lib` 检查解码器覆盖的行为。

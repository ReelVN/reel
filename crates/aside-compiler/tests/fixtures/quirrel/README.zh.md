# 源自 Quirrel 的执行用例

[English](README.md)

`provenance.json` 列出已注册的 Aside 改写及其上游来源。每个改写都有源码映射。`original/` 保存这些测试用到的原始输入和预期标准输出，来自 Quirrel 提交 `19f17df9b6ee43c91ef5c635fd45970ec76c5dbe`。[许可证](LICENSE)

`semantic_quirrel.rs` 检查原始断言的词法记号和映射后的源码范围。`quirrel_vm.rs` 编译注册的用例，验证字节码往返，然后以正常和极小的执行时间片穿插垃圾回收来执行它们。结果与上游预期标准输出逐行对照。字符串插值前缀的改动保留明确的源码映射。

```sh
cargo test --locked -p aside-compiler --test semantic_quirrel --test quirrel_vm
```

闭包和循环的改写保留嵌套捕获与同名遮蔽。顶层 `return` 的用例在显式函数里执行，代码块的局部返回改用块末尾表达式或局部结果变量，保留原有异常断言。

# Reel engine documentation

English · [简体中文](README.zh.md)

To write a game, start with the [creator guide](https://reelvn.com/en/docs/quickstart), look up names in the [API reference](https://reelvn.com/en/reference), or try a script in the [playground](https://reelvn.com/playground?lang=en).

For engine changes, start with the contract that governs the behavior you plan to change.

| Document | Contents |
| --- | --- |
| [Engine architecture](engine-architecture.md) | Module boundaries, execution, ownership, input, presentation, and media |
| [Aside language and VM](aside-language.md) | Syntax, evaluation, types, bytecode, and restoration |
| [Rust host interface](aside-host.md) | Function, property, and type registration and editor documentation |
| [Aside bytecode format](../crates/aside-vm/src/bytecode/FORMAT.md) | Instruction encoding, linkage, and runtime validation |
| [Aside performance benchmarks](../crates/aside-std/tests/vm_performance/README.md) | AWFY workloads, VM microbenchmarks, and baseline comparisons |
| [Reel package format](../crates/reel-package/FORMAT.md) | ASB sections, resource indices, and loading |
| [Developer tools](../crates/reel-dev/README.md) | Repository checks, debugging, and performance capture |
| [Web player](../crates/reel-web/README.md) | Exporting, previewing and embedding WebGPU games |
| [Android player](../crates/reel-android/README.md) | Building the runtime, exporting APKs or App Bundles and signing |

Editor hover and signature help read the English `///` documentation beside Rust declarations. Contribution rules are in [AGENTS.md](../AGENTS.md).

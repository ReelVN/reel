# Quirrel-derived execution cases

[简体中文](README.zh.md)

`provenance.json` lists the registered Aside translations and their upstream
sources. Each translation has a source map. `original/` contains the inputs and
expected stdout used by these tests from Quirrel commit
`19f17df9b6ee43c91ef5c635fd45970ec76c5dbe`. See [LICENSE](LICENSE).

`semantic_quirrel.rs` checks original assertion tokens and mapped spans.
`quirrel_vm.rs` compiles registered cases, round-trips bytecode and executes them
with normal/tiny slices and interleaved GC, comparing stdout line by line against
the upstream output. Interpolation-prefix changes retain explicit source mappings.

```sh
cargo test --locked -p aside-compiler --test semantic_quirrel --test quirrel_vm
```

Closure/loop translations retain nested and shadowed captures. Top-level-return
cases execute in explicit functions; code-block local returns use expression
tails or local result slots while preserving exception assertions.

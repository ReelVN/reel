# Reel 2.0 Overhaul Roadmap (`gemini/engine-overhaul`)

> Persistent anti-drift tracker for the multi-session architectural overhaul.
> Baseline reference: `main @ 7762bd58` (547,033 LOC Rust, 1,632 files).

## Eight Iron Laws (Check Before Every Commit)

1. **Uncompromised creative freedom**: UI, dialogue, custom shaders, audio, and embedded 2D gameplay/meta-VN tricks (DDLC Plus-level virtual OS, glitch shaders, persistent meta-memory across rollback) share one `Stage + Scope + Aside` model.
2. **Borrow proven wheels first**: Keep `reel-ui` (Masonry+Taffy), `reel-text` (Parley+HarfRust+ICU), `reel-audio` (Kira), `aside-syntax` (Rowan), `logos`, `wgpu`, `lyon`, `symphonia`, `image`. Replace slow hand-rolled wheels with `hashbrown`, `smallvec`, `postcard`, `lz4_flex`, and Lua 5.4 / Luau / QuickJS / Wren / `piccolo` VM designs.
3. **Idiomatic Rust types over defensive layers**: Validate once at boundaries; enforce internal invariants via ownership and strong types, never raw indices + repeated epoch/heap/bitmap checks.
4. **No micro-phase state machines or speculative bypasses**: If the canonical path is slow, rewrite the canonical path. Never stack fast-path mirrors or fake-counter replay loops.
5. **Coarse physical budgets only**: `BudgetPool` / `BudgetGroup` govern large physical domains (VM heap cap, GPU textures/RTs, decoded images, audio/video buffers, archive blocks). Zero `Arc<Mutex>` micro-accounting on scratch `Vec`s, meshes, or metadata.
6. **Data-oriented layout**: Keep hot structures tight for PS Vita Cortex-A9 (32 KiB L1): 8B `Value`, 24-48B heap objects, 64-96B `FrameCommand`, flat arrays & open-addressed hash tables.
7. **Pure VM boundary**: `aside-vm` knows nothing about saves, rollback, stage nodes, or dialogue. VN persistence/rollback lives cleanly in `reel-engine`.
8. **High-signal docs and tests**: Concise docs covering architecture & external contracts only; tests verify semantics, user-visible behavior, saves/rollback, and perf regressions—no `#[cfg(test)]` internal scan counters inside production structs.

## Milestones

- [ ] **M0: Foundation, Docs & Test Diet**
  - [ ] Remove dead `reel-core` contracts (`AssetIo::replace_save`, `CooperativeExecutor`, `WorkRequest`, `ProcessRequestId`).
  - [ ] Rewrite `docs/engine-architecture.{md,zh.md}` (~53 KB -> ~12-15 KB) and `docs/aside-language.{md,zh.md}` (~29 KB -> ~12-15 KB) cleanly in sync.
  - [ ] Remove dead `Session` contracts (`storage_usage`, redundant `OwnerRetirementView` mirror ledger where safe).
  - [ ] Remove 326x duplicated `for encoded in [false, true]` loops (keep dedicated round-trip suite), extract shared test harnesses, and strip production `#[cfg(test)]` white-box scan counters.
- [ ] **M1: Aside VM v2 Core Overhaul**
  - [ ] 8B NaN-boxed `Value` (48-bit inline int + boxed `BigInt(i64)` + `ObjRef(gen: u16, idx: u32)`, `#![forbid(unsafe_code)]`).
  - [ ] Contiguous per-Task `Vec<Value>` register stack + zero-copy overlapping `CallFrame`s + Lua upvalues (delete `FrameSlots` 3,003L & stack write barriers).
  - [ ] Compact typed heap objects (24-48B, cold side-table for host/reactive metadata) + flat `Shape`-indexed `Instance` fields + `Vec`/`Box<[u8]>` arrays/strings + `hashbrown` insertion-ordered `Dict` (delete `BTreeMap` chunks & per-field `Cell`s).
  - [ ] Single tight interpreter loop + per-site Inline Cache + coarse `fuel` metering (delete 43-phase `ScriptPhase`, 20-phase `NativePhase`, `scalars/`, `scalar_entry/`, `named_reads/`, `compact_derived/`, `step_costs/`, `execution_counts/`).
  - [ ] Compact Signals-style `bind`/`derive` reactive graph.
- [ ] **M2: Aside Compiler v2, 32-bit Bytecode & Language Polish**
  - [ ] Fixed-width 32-bit `u32` bytecode (`ABC`/`ABx`/`AsBx`/`sAx`) with `LoadInt16`, `AddIntImm`/`LtIntImm`, `ForRangeStep`, `GetFieldIC`/`CallMethodIC`, `CallFast`, `MakeConstTable`/`MakeConstArray`.
  - [ ] Direct-to-destination lowering + inline parameter defaults; delete `Clear`/`Clear2`/`Clear3` & 1,742L cleanup passes; delete 899L zlib `CodeStore` page cache.
  - [ ] Compact constant pool + external `game.rtp` text refs (target Umineko static RAM: 60.2 MB -> ~15-20 MB).
  - [ ] Polish Aside syntax & builtin type naming consistency; remove `root/state/flow/point/run_flow` ceremony.
  - [ ] **Gate**: AWFY 14 + microbench 5x-15x faster (match/beat CPython 3.14 no-JIT); `Havlak` peak RAM cut dramatically; Umineko static RAM verified.
- [ ] **M3: Zero-VM-Hack StoryRunner (Save / Load / History Jump / Instant Rollback)**
  - [ ] Delete `aside-vm/src/executor/snapshot.rs` (1,320L), `aside-vm/src/resume*`, compiler resume pass, and `CheckpointLoad` candidate-session swapper.
  - [ ] Implement Event-Sourced `StoryRunner` (chapter entry state + decision log + step/anchor fast-seek + in-place `Scene`/audio reconciliation + `story.record` for minigames + `allow_rollback`/`allow_save` for meta-VN tricks).
  - [ ] **Gate**: < 5 ms in-place rollback/jump without restarting VM or audio; cross-version save stability verified.
- [ ] **M4: Engine & Player 3-Layer Convergence + Incremental Sync**
  - [ ] Collapse 7 orchestration layers (`PlayerSession`/`StoryRuntime`/`AsideSessionUi`/`SessionUi`/`StageWidget`) into 3 clean layers (`Platform` -> `Player` -> `Session`).
  - [ ] Decompose `SessionVm` God Object (39 files) into clean composed subsystems.
  - [ ] Dirty-mask incremental stage property sync (stop 60-field `read_props` re-parse per dirty node) + native Rust animation tracks.
- [ ] **M5: UI / Render Performance & Coarse Physical Budgeting**
  - [ ] Strip 750+ per-`Vec`/`push_stack`/`Mesh`/`ReadDeadline` `Arc<Mutex>` micro-accounting call sites.
  - [ ] Box cold `FrameOp` variants (`FrameCommand` ~600B -> 64-96B); remove synchronous-loop cooperative `FrameBuild::step` on live frames.
  - [ ] WGPU dynamic uniform ring buffer + persistent Lyon tessellators + GXM glyph scratch buffer + plain VN fast path.
  - [ ] Unify `gpu/` and `gxm/` high-level draw/cache/glyph orchestration behind a clean backend trait.

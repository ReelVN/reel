# Reel development rules

## Source of truth

Read [engine architecture](docs/engine-architecture.md) and [Aside language](docs/aside-language.md) before editing code. Propose and resolve contract changes in those documents before implementing different behavior.

## Scope

Define each task's outcome, allowed directories, interface version, dependencies, behavior checks, and performance limits. Keep changes within that scope, and report interface conflicts to the integration owner rather than inventing a parallel API.

Respect module boundaries:
- Aside remains independent of Reel and platform libraries.
- Platform adapters hold native handles.
- Author-facing UI, portraits, text, and effects share the common stage model.

## Dependencies

Use pinned ordinary dependencies by default. Keep required borrowed implementations in single workspace crates with preserved licenses and a concise upstream provenance note. Define shared UI types in one place.

## Implementation quality

- Implement the agreed behavior end to end.
- Keep input ownership, cancellation, memory ownership, terminal results, and snapshot restoration explicit.
- Validate at agreed boundaries without stacking redundant defensive layers.
- Keep real-time audio free of allocations, file I/O, and main-thread waits.
- Use bounded queues and the documented resource accounting.
- Verify behavior and performance with reproducible commands.
- Tie diagnostics to user source locations.

## Repository hygiene

- Keep Rust implementation files within 1,500 lines (files with tests up to 2,000 lines), split by responsibility. Place unit tests with their owning module, integration tests under `tests/`, and shared test helpers in dedicated modules.
- Maintain borrowed UI code in `crates/reel-ui`, preserving its Apache-2.0 license, copyright/NOTICE, and provenance. Keep `unsafe_code = "forbid"` and native window/GPU dependencies out of UI.
- First-party validation tooling belongs in Rust tests or `crates/reel-dev`. Keep upstream reference snapshots separate from first-party tools.
- Write reproducible logs, measurements, screenshots, and generated reports under ignored `target/reel-artifacts/` or temporary storage. Track only source, concise contracts, and necessary test inputs.
- Keep documentation linked to current commands; cite fixed commits for historical measurements.

## Documentation

Record user-visible changes in `CHANGELOG.md` under `Unreleased` (and sync `CHANGELOG.zh.md`); skip internal micro-optimizations and private refactors. Move entries into a dated section on release.

Public interfaces carry English `///` documentation beside their Rust declarations. Native macros and property schemas expose the same documentation to editor tooling, and executable Aside examples in comments are checked against registered interfaces.

`docs/engine-architecture.md` and `docs/aside-language.md` record cross-module contracts, boundaries, and architectural invariants. Keep PR logs, internal heuristics, and author API parameter tables out of `docs/` (parameters and defaults live beside Rust `///` declarations).

Keep English and Chinese headings, structure, and relative links in sync across core bilingual docs (`README`, `CHANGELOG`, `docs/README`, `docs/engine-architecture`, `docs/aside-language`). Internal crate docs, format specs, host SDK docs, provenance notes, and this file stay English-only.

Tutorials live at [reelvn.com](https://reelvn.com); keep equivalent bilingual tutorial snippets identical, and preserve behavior assertions in Rust tests when moving examples out of Markdown.

## Review and delivery

Use small, independently reviewable PRs in draft mode while work is pending. Include the outcome, changed interfaces, verification commands/results, and remaining limitations.

Platform or device behavior is marked verified only after running on the target device. Focused contract checks are sufficient for acceptance when a full demo is not required.

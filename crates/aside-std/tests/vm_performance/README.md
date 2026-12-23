# Aside performance benchmarks

The [14 Are We Fast Yet? ports](awfy/PROVENANCE.md) measure whole algorithms. The
[VM kernels](kernels.aside) isolate loops, calls, fields, bindings, allocation,
reactivity and host transitions. Both run compiled, encoded Aside on the standalone
VM. Only the kernels use mock host operations. The command follows the
[Luau benchmark runner](https://github.com/luau-lang/luau/blob/658989e5a686c2983fc47bbf28c20a4733aef232/bench/bench.py)
in separating named workloads, repeated samples and comparisons with a saved run.

## Run from the repository root

```sh
cargo test --locked -p aside-std --test vm_performance
cargo bench --locked -p aside-std --bench aside -- --list
cargo bench --locked -p aside-std --bench aside -- --check
cargo bench --locked -p aside-std --bench aside -- --suite micro --save before
cargo bench --locked -p aside-std --bench aside -- --suite micro --compare before --save after
cargo bench --locked -p aside-std --bench aside -- --samples 7 Richards calls methods
cargo bench --locked -p aside-std --bench aside -- --size 100000 arithmetic
cargo bench --locked -p aside-std --bench aside -- --upstream --warmup 0 --samples 1
```

The integration test loads every AWFY module, exercises both driver conventions,
and checks kernel answers across scheduling, codec and GC modes. `--check` runs
each selected program once with its check input. Even the short Havlak input
walks a 5,213-node graph repeatedly and can take minutes. Use `--skip Havlak`
for quicker iterations. `--suite awfy` selects just the ports. `--upstream`
uses the upstream inner iteration counts or problem sizes. It can take much
longer. The host controls the number of warmups and timed runs independently.

| Workload | Check | Default | Upstream |
| --- | ---: | ---: | ---: |
| Bounce, List | 1 | 1 | 1,500 |
| Permute, Queens, Storage | 1 | 1 | 1,000 |
| Sieve | 1 | 1 | 3,000 |
| Towers | 1 | 1 | 600 |
| Json, Richards | 1 | 1 | 100 |
| Mandelbrot | 1 | 50 | 500 |
| NBody | 1 | 1,000 | 250,000 |
| CD | 10 | 10 | 250 |
| DeltaBlue | 1 | 10 | 12,000 |
| Havlak | 1 | 1 | 1,500 |
| VM kernels | 7 | 10,000 | — |

For one selected program, `--size` overrides the input. Programs with upstream
reference answers for specific sizes reject unknown answers. Havlak uses an
8,192-frame limit for its recursive traversal in this harness.

## Interpret a comparison

Each workload gets a fresh VM. The default run discards one warmup and records
five samples on that VM. Timing starts at task creation and includes execution,
host transitions, collection when due, and result delivery. Compilation,
loading, module initialization and the Rust result check are outside the timer.
The AWFY assertions in Aside run inside it. A wrong answer fails the run.

Results show median milliseconds and median absolute deviation (MAD).
Negative change means less time. Instruction counts come from the first sample.
Peak MiB is the highest VM heap charge observed since initialization, including
warmup. Process memory, GPU memory and game frame time require separate measures.

Reports under `target/reel-artifacts/aside-bench/` retain each sample, the
source digest, input, target and checkout revision at run time. Use clean
checkouts, matching compiler flags, and the same idle machine. Alternate the
execution order for small differences. Comparison rejects changed source,
inputs, warmup, OS, architecture and diagnostic runs.

## Investigate a hotspot

```sh
cargo bench --locked -p aside-std --features execution-counts --bench aside -- --warmup 0 --samples 1 --save counts Richards methods
```

Inspect `results.<name>.samples[0].counts` for opcode admissions, argument
copies, binding hits and misses, logical preparation steps and window activity.
A logical step may share a fast path with other steps. A window open can reuse
existing storage. Verify any improvement again with counters disabled.

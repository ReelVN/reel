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
cargo bench --locked -p aside-std --bench aside -- --deadline --save timed while_arith calls plain_methods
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
inputs, deadline mode, warmup, OS, architecture and diagnostic runs.

## Deadlines and comparisons

`--deadline` starts each VM slice with the player's default instruction, work
and allocation limits and a fresh 2,000,000 ns monotonic deadline. A larger
reported work or allocation minimum applies on retry. Both timing modes
collect at safe points when due. The standalone host omits the frame loop,
rendering and devices. Each timed sample records clock queries, the longest
VM slice and the number of slices exceeding 2 ms. The outer sample includes
GC and host work between slices. This is a soft deadline.

To reproduce a throughput comparison, save a release report in a clean
checkout of the reference commit, copy its JSON to the report directory
of the checkout under test, then use `--compare` in the second command.

```sh
cargo bench --locked -p aside-std --bench aside -- --warmup 1 --samples 5 --save reference
cargo bench --locked -p aside-std --bench aside -- --warmup 1 --samples 5 --compare reference --save current
```

The aggregate is the equal-weight geometric mean of reference median divided
by current median across the selected cases. A full comparison needs all 43.

## CPython 3.14 comparison

The following PowerShell commands use the same input and arithmetic as the
three core kernels in [kernels.aside](kernels.aside). The Python benchmark
reports the median per invocation over nine batches. Compare it with the
median per invocation of each Aside mode on the same machine.

```powershell
cargo bench --locked --offline -p aside-std --bench aside -- --samples 9 while_arith calls plain_methods
cargo bench --locked --offline -p aside-std --bench aside -- --deadline --samples 9 while_arith calls plain_methods
$env:PYTHON_JIT = '0'
@'
import sys
import statistics, timeit
assert sys.implementation.name == "cpython" and sys.version_info[:2] == (3, 14)
assert not sys._jit.is_enabled()
print(sys.version)
def while_arith(n):
    result=0
    i=0
    while i < n:
        result+=(i*3+1)%97
        i+=1
    return result
def step(value):
    return value*3+1
def calls(n):
    result=0
    for i in range(n):
        result+=step(i)
    return result
class Plain:
    def __init__(self):
        self.value=7
        self.offset=3
    def read(self):
        return self.value+self.offset
def plain_methods(n):
    value=Plain()
    result=0
    for i in range(n):
        result+=value.read()
    return result
assert while_arith(10000)==sum((i*3+1)%97 for i in range(10000))
assert calls(10000)==149995000
assert plain_methods(10000)==100000
for fn in (while_arith, calls, plain_methods):
    runs = timeit.repeat("fn(10000)", globals={"fn": fn}, repeat=9, number=30)
    samples = [seconds * 1000 / 30 for seconds in runs]
    print(fn.__name__, "median ms", statistics.median(samples), samples)
'@ | python -B -
```

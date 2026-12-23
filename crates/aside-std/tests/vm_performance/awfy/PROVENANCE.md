# Are We Fast Yet? for Aside

The fourteen programs here are ports of [Are We Fast Yet? at `18be3568b6`](https://github.com/smarr/are-we-fast-yet/tree/18be3568b637d26f84fb6b2d2aa108436cd7cfb9). They are inputs to the Rust benchmark driver and are not linked into games. The sources retain their individual terms and notices. [Upstream overview](LICENSE.md) and [SOM authors](AUTHORS.md) reproduce the upstream `LICENSE.md` and `AUTORS.md`.

| Aside files | Upstream sources under `benchmarks/` | Notices |
| --- | --- | --- |
| Bounce, List, Permute, Queens, Sieve, Storage, Towers, random, repeat | Corresponding Python programs, `Python/som/random.py`, `Python/benchmark.py` | [SOM MIT](LICENSE-MIT) |
| Json and json_input | `Python/json.py` including the full RAP input, with the JavaScript parser as a reference | [Stefan Marr, MIT](LICENSE-MIT) |
| NBody and Mandelbrot | `Python/nbody.py`, `Python/mandelbrot.py` | [Benchmarks Game BSD](LICENSE.md) and [Mandelbrot header](mandelbrot.aside) |
| vector and graphs | `JavaScript/som.js` | Stefan Marr, MIT headers in both files |
| CD | `JavaScript/cd.js` | Purdue and Apple BSD notice in [cd.aside](cd.aside) |
| Havlak | `JavaScript/havlak.js` | Google, [Apache-2.0](../../../../../LICENSE-APACHE) |
| DeltaBlue and Richards | `JavaScript/deltablue.js`, `JavaScript/richards.js`, SOM references | Mario Wolczko, [upstream terms](LICENSE.md) |

The translation uses Aside objects, closures, fixed-size array storage and shared SOM containers. Separate fragments assemble into one module per program. The default inner loop checks every result. The five programs with problem-size arguments keep their individual drivers and reference answers. See the [benchmark guide](../README.md) for input sizes and commands.

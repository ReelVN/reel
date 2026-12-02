# Reel browser preview

Embed a live Aside snippet in a web page or playground. The preview runs the shared Reel compiler, runtime, UI projection, and WGPU renderer on a `<canvas>`, starting a fresh session per run with assets supplied by the host page.

## Build

Install the `wasm32-unknown-unknown` target for Reel's pinned Rust toolchain and `wasm-bindgen-cli` **0.2.129**, then run from the repository root:

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --release --target wasm32-unknown-unknown -p reel-web
wasm-bindgen target/wasm32-unknown-unknown/release/reel_web.wasm --target web --remove-name-section --out-name reel_web --out-dir target/reel-web
```

Copy [`web/preview.js`](web/preview.js) and [`web/preview.d.ts`](web/preview.d.ts) beside the generated `reel_web.js` and `reel_web_bg.wasm`. Serve over HTTPS or localhost with `Content-Type: application/wasm` (ideally gzip- or Brotli-compressed). A WebGPU-capable browser is required.

The WASM module loads once per page and can drive multiple canvases; mount previews lazily when the reader runs a snippet.

## Embed

Size the canvas via CSS. The preview ticks while its page has focus, and the canvas receives keyboard input while focused.

```js
import { mountPreview } from "./reel/preview.js";

const preview = await mountPreview(document.querySelector("canvas"), {
    assets: { "fonts/body.ttf": new URL("./fonts/body.ttf", import.meta.url) },
    onError: (error) => console.error(error),
});

const result = preview.run('fn main() { stage.replace(text("Hello, Reel")); }');
if (result.status === "compile_error") showDiagnostics(result.diagnostics);
```

- Editor contents compile as `src/main.aside` with `build.target == "web"`.
- Positioned diagnostics include zero-based line, UTF-16 column, and UTF-8 byte offsets; errors without a span report `null` positions. Runtime faults invoke `onError`.
- Asset keys match logical paths in Aside (`fonts/body.ttf` acts as the default font when supplied) and accept URLs or bytes.
- Call `preview.dispose()` when unmounting the canvas.
- Effects compile to WGSL per preview session.

## Editor analysis

Run `WebAnalysis` from a Web Worker to provide LSP-style editor queries without a canvas or WebGPU:

- Call `setSource(source)` before querying `completion(line, character)`, `hover(line, character)`, or `diagnostics()`.
- Queries return LSP JSON with zero-based UTF-16 positions.

For a standalone runnable demo, copy [`web/example.html`](web/example.html) into the bundle directory and place `AtkinsonHyperlegible-Regular.ttf` and `OFL.txt` from [the test fixtures](../../tests/fixtures/fonts/atkinson-hyperlegible) under `assets/`. Audio, video, and persistent saves require the native player.

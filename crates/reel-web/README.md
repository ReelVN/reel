# Reel browser preview

Run an Aside snippet on a `<canvas>` with Reel's compiler, runtime, UI and WGPU renderer. The host page supplies assets. Audio, video and persistent saves require the native player.

## Build

Install `wasm-bindgen-cli` **0.2.129** to match `Cargo.lock`. Run these commands from the repository root with Reel's pinned Rust toolchain.

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --release --target wasm32-unknown-unknown -p reel-web
wasm-bindgen target/wasm32-unknown-unknown/release/reel_web.wasm --target web --remove-name-section --out-name reel_web --out-dir target/reel-web
```

Copy [`web/preview.js`](web/preview.js) and [`web/preview.d.ts`](web/preview.d.ts) beside the generated `reel_web.js` and `reel_web_bg.wasm`. Serve over HTTPS or localhost with `Content-Type: application/wasm` (ideally gzip- or Brotli-compressed). A WebGPU-capable browser is required.

To try the [standalone demo](web/example.html), copy `web/example.html` into the bundle directory. Place `AtkinsonHyperlegible-Regular.ttf` and `OFL.txt` from [the font fixtures](../../tests/fixtures/fonts/atkinson-hyperlegible) under `assets/` alongside it.

## Embed

Size the canvas with CSS. Click or tap the canvas to give it keyboard focus. Multiple canvases on a page share one WebAssembly module.

```js
import { mountPreview } from "./reel/preview.js";

const preview = await mountPreview(document.querySelector("canvas"), {
    assets: { "fonts/body.ttf": new URL("./fonts/body.ttf", import.meta.url) },
    onError: (error) => console.error(error),
});

const result = preview.run('fn main() { stage.replace(text("Hello, Reel")); }');
if (result.status === "compile_error") console.error(result.diagnostics);
if (result.status === "runtime_error") console.error(result.message);
```

- Each `run` stops the previous playback and compiles `src/main.aside` with `build.target == "web"`. A successful run returns `{ status: "running" }` and starts a fresh session with effects compiled to WGSL.
- `run` returns compilation diagnostics or a startup error directly. Playback failures after startup go to `onError`. Diagnostic positions use zero-based lines, UTF-16 columns and UTF-8 byte offsets. Errors without a source span have `null` positions.
- Use the same asset paths as in Aside. The preview uses `fonts/body.ttf` as the default font when supplied. To add or replace an asset, call `await preview.setAsset(path, urlOrBytes)` before the next run.
- Call `preview.dispose()` when removing the canvas. You can also pass an `AbortSignal` as `signal` to cancel pending asset loads and dispose the preview.

## Editor analysis

Run `WebAnalysis` in a Web Worker for editor queries without a canvas or WebGPU.

- Call `setSource(source)` before querying `completion(line, character)`, `hover(line, character)`, or `diagnostics()`.
- Parse the returned JSON strings with `JSON.parse`. Line numbers and UTF-16 character offsets start at zero.

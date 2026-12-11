# Reel browser player

Run a compiled game with `mountGame` or try a single Aside file with `mountPreview`. Both use the shared Reel player on a WebGPU canvas. Serve the page over HTTPS or localhost.

## Export a game

Run these commands in the game project with the Reel CLI and its Web runtime installed.

```sh
reel export --release -t web
reel serve dist/web/release
```

Open the address printed by `reel serve`. To publish the game, copy the entire `dist/web/release/` directory to a static host. Set the MIME type of `.wasm` files to `application/wasm`. The generated page loads the compiled project, all language catalogs and the selected Web resources. No browser-side source compilation is needed.

- The combined size of `game.asb`, `game.rtp` and all RPK volumes must fit within **256 MiB** before archive decompression. The browser downloads the archives at startup and decodes resources on demand. Use smaller files in `resources/@web/` when necessary.
- The browser stores saves and persistent data in `localStorage`. Set a stable, unique `[web]` `id` in `distribution.toml` to keep saves when moving a game within the same origin. Without an ID, the ASB URL identifies the game, ignoring its query and fragment. Storage denial or quota exhaustion fails the script's storage request and preserves the previous record.
- Audio plays once the browser allows the Web Audio context to run. A tap, click or key press on the page can activate sound. Format support follows the browser's `decodeAudioData`. The player retains at most 128 MiB of decoded PCM. Queued clips may have gaps between segments. Video playback is unavailable.

## Build the runtime

Install `wasm-bindgen-cli` **0.2.129** to match `Cargo.lock`. Run these commands from the repository root with Reel's pinned Rust toolchain.

```sh
rustup target add wasm32-unknown-unknown
cargo build --locked --release --target wasm32-unknown-unknown -p reel-web --no-default-features
wasm-bindgen target/wasm32-unknown-unknown/release/reel_web.wasm --target web --remove-name-section --out-name reel_web --out-dir target/reel-web
```

Copy [`web/preview.js`](web/preview.js) and [`web/preview.d.ts`](web/preview.d.ts) beside the generated `reel_web.js` and `reel_web_bg.wasm`. Pass that directory to `reel export --release -t web --runtime PATH` to use this build.

For `mountPreview`, `WebAnalysis` or the demo, omit `--no-default-features` to include the compiler and editor services. The player bundled with the CLI only runs compiled games.

To try the [standalone demo](web/example.html), copy `web/example.html` into the bundle directory. Place `AtkinsonHyperlegible-Regular.ttf` and `OFL.txt` from [the font fixtures](../../tests/fixtures/fonts/atkinson-hyperlegible) under `assets/` alongside it.

## Embed a game

Size the canvas with CSS. Click or tap the canvas to give it keyboard focus. Multiple canvases on a page share one WebAssembly module.

For a custom page, place the runtime in `./reel/` and the output of `reel export --release -t web --data-only` in `./game/`. Keep all archive volumes next to the ASB. The loader passes the ASB query string to each archive request and rejects redirects.

```js
import { mountGame } from "./reel/preview.js";

const game = await mountGame(document.querySelector("canvas"), {
    code: "./game/game.asb",
    saveKey: "org.example.lasttrain",
    locale: navigator.language,
    onProgress: (bytes) => console.log("Game bytes loaded", bytes),
    onAudioBlocked: (blocked) => {
        if (blocked) console.log("Tap the page to enable sound.");
    },
    onError: (error) => console.error(error),
    onExit: () => console.log("Game exited."),
});
```

Loading or startup failures reject `mountGame`. Later errors go to `onError`. The script's `game.exit()` triggers `onExit`. Call `game.dispose()` when removing the canvas, or pass an `AbortSignal` as `signal` to cancel downloads and playback. Cancellation and disposal do not trigger `onExit`.

## Preview a snippet

The page supplies the preview assets. Snippets run without the game's persistent storage and media services.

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

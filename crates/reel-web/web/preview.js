import init, { WebGame, WebPreview } from "./reel_web.js";

let initialization;

function initialize() {
    initialization ??= init().catch((error) => {
        initialization = undefined;
        throw error;
    });
    return initialization;
}

async function loadAsset(source, signal) {
    if (source instanceof Uint8Array) return source;
    const response = await fetch(source, { signal });
    if (!response.ok) {
        throw new Error(`Could not load preview asset ${source} (HTTP ${response.status}).`);
    }
    return new Uint8Array(await response.arrayBuffer());
}

const buttons = [1, 4, 2];
const navigationKeys = new Set(["Space", "Enter", "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"]);

async function downloadGameFile(url, signal, progress) {
    const response = await fetch(url, { signal, redirect: "error" });
    if (!response.ok || !response.body) {
        throw new Error(`Could not load ${url.pathname} (HTTP ${response.status}).`);
    }
    const available = WebGame.byteLimit() - progress.loaded;
    const length = response.headers.has("Content-Encoding") ? 0
        : Number(response.headers.get("Content-Length"));
    if (length > available) throw new Error("Game download exceeds 256 MiB.");
    // Hosts may omit Content-Length or compress a file in transit. Enforce the
    // limit on the actual ASB/RTP/RPK bytes before allocating each larger buffer.
    let bytes = new Uint8Array(length);
    let written = 0;
    const reader = response.body.getReader();
    try {
        while (true) {
            const { value, done } = await reader.read();
            if (done) break;
            const end = written + value.length;
            if (end > available) throw new Error("Game download exceeds 256 MiB.");
            if (end > bytes.length) {
                const capacity = Math.min(available, Math.max(end, bytes.length * 2));
                const next = new Uint8Array(capacity);
                next.set(bytes);
                bytes = next;
            }
            bytes.set(value, written);
            written = end;
            progress.loaded += value.length;
            progress.notify?.(progress.loaded);
            signal.throwIfAborted();
        }
    } finally {
        reader.releaseLock();
    }
    return bytes.subarray(0, written);
}

export async function mountGame(canvas, options = {}) {
    const { code = "game.asb", locale, onError, onExit, onProgress } = options;
    const url = new URL(code, canvas.ownerDocument.baseURI);
    if (url.protocol !== "https:" && url.protocol !== "http:") {
        throw new Error("Serve Reel games over HTTPS or localhost.");
    }
    const saveKey = options.saveKey ?? url.origin + url.pathname;
    if (typeof saveKey !== "string" || !saveKey) throw new Error("Expected a nonempty saveKey.");
    const lifetime = new AbortController();
    const signal = options.signal
        ? AbortSignal.any([options.signal, lifetime.signal]) : lifetime.signal;
    const dispose = () => lifetime.abort();
    signal.throwIfAborted();
    const view = canvas.ownerDocument.defaultView;
    view.addEventListener("pagehide", dispose, { signal });
    let audio;
    function getAudioContext() {
        if (audio) return audio;
        audio = new view.AudioContext();
        const resume = () => {
            if (audio.state === "suspended" && !canvas.ownerDocument.hidden) {
                audio.resume().catch((error) => {
                    if (!signal.aborted) onError?.(error);
                });
            }
        };
        const status = () => options.onAudioBlocked?.(
            audio.state === "suspended" && !canvas.ownerDocument.hidden,
        );
        for (const type of ["pointerdown", "pointerup", "keydown"]) {
            view.addEventListener(type, resume, { signal, capture: true });
        }
        canvas.ownerDocument.addEventListener("visibilitychange", () => {
            if (canvas.ownerDocument.hidden) audio.suspend().catch(() => {});
            else resume();
        }, { signal });
        audio.addEventListener("statechange", status, { signal });
        signal.addEventListener("abort", () => audio.close().catch(() => {}), { once: true });
        status();
        return audio;
    }
    let game;
    try {
        await initialize();
        signal.throwIfAborted();
        const progress = { loaded: 0, notify: onProgress };
        game = new WebGame(await downloadGameFile(url, signal, progress));
        for (const path of game.archiveNames()) {
            // ASB paths have already passed the archive path validator. Escape
            // every component so literal %, ? and # cannot alter the request URL.
            const archive = new URL(path.split("/").map(encodeURIComponent).join("/"), url);
            archive.search = url.search;
            game.addArchive(await downloadGameFile(archive, signal, progress));
        }
        await mountPlayer(canvas, {
            locale, signal,
            onError(error) {
                dispose();
                (onError ?? console.error)(error);
            },
            onExit() {
                dispose();
                onExit?.();
            },
        }, (player) => {
            const release = game;
            game = undefined; // wasm-bindgen transfers ownership even if startup fails.
            player.startGame(release, saveKey, getAudioContext);
        });
        return { dispose };
    } catch (error) {
        dispose();
        game?.free();
        throw error;
    }
}

export function mountPreview(canvas, options = {}) {
    if (!WebPreview.prototype.run) {
        return Promise.reject(new Error("Source previews require a Reel runtime built with the authoring feature."));
    }
    return mountPlayer(canvas, options);
}

async function mountPlayer(canvas, options, startGame) {
    const { assets = {}, locale = "en", onError = console.error, onExit, signal } = options;
    signal?.throwIfAborted();
    const [, inputs] = await Promise.all([
        initialize(),
        Promise.all(Object.entries(assets).map(async ([path, source]) => [
            path, await loadAsset(source, signal),
        ])),
    ]);
    signal?.throwIfAborted();
    const player = await WebPreview.create(canvas, locale);

    const lifetime = new AbortController();
    const view = canvas.ownerDocument.defaultView;
    const keys = new Set();
    let heldButtons = 0;
    let animation;
    let observer;
    let addedTabIndex = false;
    let running = false;
    let size = {};

    function stopFrames() {
        running = false;
        if (animation !== undefined) view.cancelAnimationFrame(animation);
        animation = undefined;
    }

    function startFrames() {
        player.focus(canvas.ownerDocument.hasFocus());
        running = true;
        animation = view.requestAnimationFrame(frame);
    }

    function dispose() {
        if (lifetime.signal.aborted) return;
        lifetime.abort();
        stopFrames();
        observer?.disconnect();
        if (addedTabIndex) canvas.removeAttribute("tabindex");
        player.free();
    }

    function resize(width, height) {
        if (width <= 0 || height <= 0) return;
        const scale = view.devicePixelRatio;
        const pixels = {
            width: Math.max(1, Math.round(width * scale)),
            height: Math.max(1, Math.round(height * scale)),
            scale,
        };
        if (pixels.width !== size.width || pixels.height !== size.height || scale !== size.scale) {
            player.resize(pixels.width, pixels.height, pixels.scale);
            size = pixels;
        }
    }

    function report(error) {
        stopFrames();
        onError(error);
    }

    function frame() {
        animation = undefined;
        try {
            if (player.frame()) {
                animation = view.requestAnimationFrame(frame);
            } else {
                stopFrames();
                onExit?.();
            }
        } catch (error) {
            report(error);
        }
    }

    function pointerButtons(next) {
        if (heldButtons === next) return;
        for (const [button, bit] of buttons.entries()) {
            if ((heldButtons ^ next) & bit) player.pointerButton(button, (next & bit) !== 0);
        }
        heldButtons = next;
    }

    function movePointer(event) {
        const rect = canvas.getBoundingClientRect();
        if (rect.width === 0 || rect.height === 0) return;
        const x = (event.clientX - rect.left) * canvas.offsetWidth / rect.width - canvas.clientLeft;
        const y = (event.clientY - rect.top) * canvas.offsetHeight / rect.height - canvas.clientTop;
        player.pointerMove(x, y);
    }

    function pointer(event) {
        if (!running || !event.isPrimary) return;
        movePointer(event);
        pointerButtons(event.buttons);
    }

    function cancelPointer() {
        if (!running) return;
        player.pointerCancel();
        heldButtons = 0;
    }

    function wheel(event) {
        if (!running || event.ctrlKey || canvas.ownerDocument.activeElement !== canvas) return;
        event.preventDefault();
        movePointer(event);
        const units = event.deltaMode;
        const xScale = units === WheelEvent.DOM_DELTA_PAGE ? canvas.clientWidth
            : units === WheelEvent.DOM_DELTA_LINE ? 16 : 1;
        const yScale = units === WheelEvent.DOM_DELTA_PAGE ? canvas.clientHeight
            : units === WheelEvent.DOM_DELTA_LINE ? 16 : 1;
        player.scroll(event.deltaX * xScale, event.deltaY * yScale);
    }

    function key(event) {
        if (!running || !event.code) return;
        // A key pressed before IME composition can be released during it.
        if (event.isComposing && event.type === "keydown") return;
        if (!event.isComposing && navigationKeys.has(event.code)) event.preventDefault();
        if (event.type === "keydown") {
            if (!keys.has(event.code)) {
                keys.add(event.code);
                player.key(event.code, event.key, true);
            }
        } else if (keys.delete(event.code)) {
            player.key(event.code, event.key, false);
        }
    }

    function cancelCanvasInput() {
        if (keys.size) {
            keys.clear();
            player.cancelInput();
        }
        if (heldButtons) cancelPointer();
    }

    function focus(focused) {
        if (!running) return;
        player.focus(focused);
        if (!focused) {
            keys.clear();
            if (heldButtons) cancelPointer();
        }
    }

    function listen(target, name, handler, eventOptions) {
        target.addEventListener(name, (event) => {
            try {
                handler(event);
            } catch (error) {
                report(error);
            }
        }, { ...eventOptions, signal: lifetime.signal });
    }

    function requireOpen() {
        if (lifetime.signal.aborted) throw new Error("The Reel preview has been disposed.");
    }

    try {
        signal?.throwIfAborted();
        for (const [path, bytes] of inputs) player.setAsset(path, bytes);
        if (!canvas.hasAttribute("tabindex")) {
            canvas.tabIndex = 0;
            addedTabIndex = true;
        }
        resize(canvas.clientWidth, canvas.clientHeight);
        observer = new ResizeObserver(([entry]) => {
            try {
                resize(entry.contentRect.width, entry.contentRect.height);
            } catch (error) {
                report(error);
            }
        });
        observer.observe(canvas);
        listen(view, "resize", () => resize(canvas.clientWidth, canvas.clientHeight));
        listen(canvas, "pointerdown", (event) => {
            if (!running || !event.isPrimary) return;
            canvas.focus({ preventScroll: true });
            if (event.isTrusted) canvas.setPointerCapture(event.pointerId);
            pointer(event);
        });
        for (const type of ["pointermove", "pointerup"]) listen(canvas, type, pointer);
        listen(canvas, "pointerleave", (event) => {
            if (running && event.isPrimary && !heldButtons) player.pointerMove(-1, -1);
        });
        listen(canvas, "pointercancel", (event) => { if (event.isPrimary) cancelPointer(); });
        listen(canvas, "lostpointercapture", (event) => {
            if (event.isPrimary && heldButtons) cancelPointer();
        });
        listen(canvas, "wheel", wheel, { passive: false });
        listen(canvas, "keydown", key);
        listen(canvas, "keyup", key);
        listen(canvas, "blur", cancelCanvasInput);
        listen(view, "focus", () => focus(true));
        listen(view, "blur", () => focus(false));
        if (signal) listen(signal, "abort", dispose);
        if (startGame) {
            startGame(player);
            startFrames();
        }
    } catch (error) {
        dispose();
        throw error;
    }

    return {
        run(source) {
            requireOpen();
            stopFrames();
            keys.clear();
            heldButtons = 0;
            const result = JSON.parse(player.run(source));
            if (result.status === "running") startFrames();
            return result;
        },
        async setAsset(path, source) {
            requireOpen();
            const bytes = await loadAsset(source, lifetime.signal);
            requireOpen();
            player.setAsset(path, bytes);
        },
        dispose,
    };
}

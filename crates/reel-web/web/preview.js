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

// Escape each validated path component so %, ? and # remain literal.
function gameFile(code, path) {
    const file = new URL(path.split("/").map(encodeURIComponent).join("/"), code);
    file.search = code.search;
    return file;
}

async function readBytes(response, signal, limit, progress) {
    const size = response.headers.has("Content-Encoding") ? 0
        : Number(response.headers.get("Content-Length"));
    const reader = response.body.getReader();
    try {
        if (!Number.isSafeInteger(size) || size < 0 || size > limit) {
            throw new Error(`Invalid size for ${response.url} (limit ${limit} bytes).`);
        }
        // Content-Length may be missing or refer to a compressed startup file.
        let bytes = new Uint8Array(progress ? size : limit);
        let written = 0;
        while (true) {
            signal.throwIfAborted();
            const { value, done } = await reader.read();
            if (done) break;
            const end = written + value.length;
            if (end > limit) throw new Error(`Download exceeds ${limit} bytes for ${response.url}.`);
            if (end > bytes.length) {
                const next = new Uint8Array(Math.min(limit, Math.max(end, bytes.length * 2)));
                next.set(bytes);
                bytes = next;
            }
            bytes.set(value, written);
            written = end;
            if (progress) {
                progress.loaded += value.length;
                progress.notify?.(progress.loaded);
            }
        }
        signal.throwIfAborted();
        return bytes.subarray(0, written);
    } catch (error) {
        reader.cancel().catch(() => {});
        throw error;
    } finally {
        reader.releaseLock();
    }
}

async function downloadRange(code, range, signal, progress) {
    const { file, fileOffset: start, fileSize: total, length } = range;
    const url = file ? gameFile(code, file) : code;
    const end = start + length - 1;
    const response = await fetch(url, {
        headers: { Range: `bytes=${start}-${end}` },
        redirect: "error",
        cache: "no-store",
        signal,
    });
    const partial = response.status === 206 &&
        response.headers.get("Content-Range") === `bytes ${start}-${end}/${total}`;
    const whole = response.status === 200 && start === 0 && length === total;
    const encoding = response.headers.get("Content-Encoding");
    if ((!partial && !whole) || !response.body || (encoding && encoding !== "identity")) {
        // Don't buffer a multi-GB volume when the host ignores Range.
        response.body?.cancel().catch(() => {});
        throw new Error(`Cannot read ${url.pathname} (HTTP ${response.status}). Serve byte ranges with Content-Range and no compression.`);
    }
    const bytes = await readBytes(response, signal, length, progress);
    if (bytes.length !== length) throw new Error(`Incomplete range from ${url.pathname}.`);
    return bytes;
}

// Survive repacking or updating unrelated assets. Cache failures never prevent
// a game from starting. The per-origin cache holds up to 256 one-MiB chunks.
function rangeLoader(code, lifetime) {
    const prefix = new URL(code);
    prefix.search = "";
    prefix.hash = "";
    // Accessing window.caches itself can throw when storage is disabled.
    async function openCache() {
        return globalThis.caches?.open("reel-ranges-v1");
    }
    const storage = openCache().catch(() => null);
    // Each Response retains up to 1 MiB. Cache persistence is optional, so
    // skip a write when storage falls behind instead of blocking playback.
    const maxPendingWrites = 4;
    let writeCount = 0;
    const pendingWrites = new Map();
    let evicting = false;
    let recheck = false;

    function scheduleEviction(cache) {
        if (evicting) {
            recheck = true;
            return;
        }
        evicting = true;
        (async () => {
            try {
                do {
                    recheck = false;
                    const keys = await cache.keys();
                    if (keys.length > 256) {
                        await Promise.all(
                            keys.slice(0, keys.length - 224).map((old) => cache.delete(old)),
                        );
                    }
                } while (recheck);
            } catch {
                // Best-effort eviction; ignore storage errors.
            } finally {
                evicting = false;
            }
        })();
    }

    function persistChunk(cache, hash, key, response) {
        let active = pendingWrites.get(hash);
        if (!active) {
            active = new Set();
            pendingWrites.set(hash, active);
        }
        const write = (async () => {
            try {
                // Cache Storage rejects 206 responses. Store each chunk as a
                // complete response. Check after insertion so concurrent tabs
                // share the same limit. Evict the oldest keys in batches.
                await cache.put(key, response);
                scheduleEviction(cache);
            } catch {
                // A quota error must not discard the bytes already fetched.
            }
        })();
        writeCount++;
        active.add(write);
        write.finally(() => {
            writeCount--;
            active.delete(write);
            if (active.size === 0) pendingWrites.delete(hash);
        });
    }

    async function load(range, request) {
        const { hash, assetOffset, length } = range;
        const signal = AbortSignal.any([lifetime, request]);
        const cache = await storage;
        signal.throwIfAborted();
        const key = `${prefix}?reel=${hash}&start=${assetOffset}&length=${length}`;
        if (cache) {
            try {
                const hit = await cache.match(key);
                if (hit?.body) {
                    const bytes = await readBytes(hit, signal, length);
                    if (bytes.length === length) return bytes;
                }
            } catch {
                // Eviction, corrupt entries and denied storage fall back to HTTP.
            }
        }
        signal.throwIfAborted();
        const bytes = await downloadRange(code, range, signal);
        signal.throwIfAborted();
        if (cache && writeCount < maxPendingWrites && length <= (1 << 20)) {
            persistChunk(cache, hash, key, new Response(bytes));
        }
        return bytes;
    }

    async function invalidate(hash) {
        const cache = await storage;
        if (!cache) return;
        while (true) {
            const active = pendingWrites.get(hash);
            if (!active || active.size === 0) break;
            await Promise.allSettled([...active]);
        }
        try {
            const keys = await cache.keys();
            const match = `${prefix}?reel=${hash}&`;
            await Promise.all(
                keys.filter((key) => key.url.startsWith(match)).map((key) => cache.delete(key)),
            );
        } catch {
            // Corrupt content is rejected by the engine even if deletion fails.
        }
    }
    return { load, invalidate };
}

function mediaSession(document, code, files, signal, options) {
    const view = document.defaultView;
    const streams = new Map();
    let audio;
    let lastBlocked = false;

    function status() {
        const blocked = audio?.state === "suspended" || [...streams.values()].some(state => state.blocked);
        const show = blocked && !document.hidden && !signal.aborted;
        if (show !== lastBlocked) {
            lastBlocked = show;
            options.onAudioBlocked?.(show);
        }
    }

    function getAudioContext() {
        if (!audio) {
            audio = new view.AudioContext();
            audio.addEventListener("statechange", status, { signal });
            status();
        }
        return audio;
    }

    function getMediaElement(source, video) {
        const file = files.get(source);
        if (!file) throw new Error(`Missing Web media file for ${source}.`);
        const element = document.createElement(video ? "video" : "audio");
        if (!video && !element.canPlayType('audio/ogg; codecs="opus"')) {
            throw new Error("Reel audio requires Ogg Opus playback (Safari 18.4 or newer).");
        }
        const state = { playing: false, blocked: false };
        streams.set(element, state);
        if (video) {
            element.playsInline = true;
            if (element.requestVideoFrameCallback) {
                const frame = (_, metadata) => {
                    element.reelFrame = metadata.mediaTime;
                    state.token = element.requestVideoFrameCallback(frame);
                };
                state.token = element.requestVideoFrameCallback(frame);
            }
        }
        element.preservesPitch = false;
        element.crossOrigin = "anonymous";
        element.preload = "auto";
        element.src = new URL(file, code).href;
        return element;
    }

    function playMedia(element, playing) {
        const state = streams.get(element);
        if (!state) return;
        // Ignore delayed rejections after a pause, replacement or disposal.
        state.attempt = undefined;
        state.playing = playing;
        state.blocked = false;
        if (!playing || signal.aborted || document.hidden) {
            element.pause();
            if (playing == null || signal.aborted) {
                streams.delete(element);
                if (state.token !== undefined) element.cancelVideoFrameCallback(state.token);
                element.removeAttribute("src");
                element.load();
            }
        } else {
            const attempt = element.play();
            state.attempt = attempt;
            attempt.catch((error) => {
                if (state.attempt !== attempt || signal.aborted) return;
                if (error.name === "NotAllowedError") state.blocked = true;
                else element.reelPlaybackError = String(error);
                status();
            });
        }
        status();
    }

    function resume() {
        if (document.hidden) return;
        if (audio?.state === "suspended") {
            audio.resume().catch((error) => {
                if (!signal.aborted) options.onError?.(error);
            });
        }
        for (const [element, state] of streams) {
            if (state.blocked) playMedia(element, true);
        }
    }

    for (const type of ["pointerdown", "pointerup", "keydown"]) {
        view.addEventListener(type, resume, { signal, capture: true });
    }
    document.addEventListener("visibilitychange", () => {
        if (document.hidden) audio?.suspend().catch(() => {});
        else resume();
        for (const [element, state] of streams) {
            if (state.playing && !element.ended) playMedia(element, true);
        }
        status();
    }, { signal });
    signal.addEventListener("abort", () => {
        for (const element of streams.keys()) playMedia(element, null);
        audio?.close().catch(() => {});
    }, { once: true });
    return { getAudioContext, getMediaElement, playMedia };
}

async function archiveIndexes(code, names, ranges, limit, signal) {
    const headerBytes = 160; // REELPAK
    const maxConcurrency = 6;
    if (!Array.isArray(ranges) || ranges.length !== names.length) throw new Error("Web index ranges do not match the archive list");
    let remaining = limit;
    for (const [size, length] of ranges) {
        remaining -= headerBytes + length;
        if (!Number.isSafeInteger(size) || !Number.isSafeInteger(length) ||
            length < 0 || length > size - headerBytes || remaining < 0) throw new Error("Invalid Web index range");
    }
    const indexes = names.map((_, i) => new Uint8Array(headerBytes + ranges[i][1]));
    const tasks = [];
    for (const [i, file] of names.entries()) {
        const [fileSize, length] = ranges[i];
        tasks.push({ file, fileSize, fileOffset: 0, length: headerBytes, target: indexes[i], destOffset: 0 });
        if (length > 0) {
            tasks.push({ file, fileSize, fileOffset: fileSize - length, length, target: indexes[i], destOffset: headerBytes });
        }
    }
    const local = new AbortController();
    const taskSignal = AbortSignal.any([signal, local.signal]);
    let next = 0;
    async function worker() {
        while (next < tasks.length) {
            taskSignal.throwIfAborted();
            const task = tasks[next++];
            const bytes = await downloadRange(
                code,
                { file: task.file, fileSize: task.fileSize, fileOffset: task.fileOffset, length: task.length },
                taskSignal,
            );
            task.target.set(bytes, task.destOffset);
        }
    }
    try {
        await Promise.all(Array.from({ length: Math.min(maxConcurrency, tasks.length) }, worker));
    } catch (error) {
        local.abort();
        throw error;
    }
    return indexes;
}

export async function mountGame(canvas, options = {}) {
    const { code = "game.asb", locale, onError, onExit, onProgress } = options;
    const activeLocale = locale ?? "en";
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
    let game;
    let player;
    try {
        const manifestUrl = gameFile(url, "game.web.json");
        const manifestPromise = fetch(manifestUrl, { signal, redirect: "error", cache: "no-cache" });
        manifestPromise.then((response) => {
            if (signal.aborted) response.body?.cancel().catch(() => {});
        }, () => {});

        await initialize();
        signal.throwIfAborted();

        const playerPromise = WebPreview.create(canvas, activeLocale).then((created) => {
            if (signal.aborted) {
                created.free();
                return undefined;
            }
            player = created;
            return created;
        });
        playerPromise.catch(() => {});

        const progress = { loaded: 0, notify: onProgress };
        const manifestResponse = await manifestPromise;
        if (manifestResponse.status !== 200 || !manifestResponse.body) {
            manifestResponse.body?.cancel().catch(() => {});
            throw new Error(`Could not load ${manifestUrl.pathname} (HTTP ${manifestResponse.status}).`);
        }
        const index = await readBytes(manifestResponse, signal, WebGame.manifestLimit(), progress);
        const json = new TextDecoder("utf-8", { fatal: true }).decode(index);
        const { code: [fileSize, length], ranges } = JSON.parse(json);
        if (!Number.isSafeInteger(fileSize) || fileSize > 0x7fffffff ||
            !Number.isSafeInteger(length) || length <= 0 || length > fileSize || length > WebGame.bootFileLimit()) {
            throw new Error("Invalid ASB directory length.");
        }
        const loader = rangeLoader(url, signal);
        const prefix = await downloadRange(url, { fileOffset: 0, fileSize, length }, signal, progress);
        game = new WebGame(prefix, fileSize, loader);
        const indexes = await archiveIndexes(url, game.archiveNames(), ranges, WebGame.manifestLimit(), signal);
        await game.setResources(json, indexes, loader, activeLocale);
        const media = mediaSession(canvas.ownerDocument, url, game.mediaFiles(), signal, options);
        const createdPlayer = await playerPromise;
        signal.throwIfAborted();
        player = undefined; // mountPlayer takes ownership of createdPlayer.
        await mountPlayer(canvas, {
            locale: activeLocale, signal,
            onError(error) {
                dispose();
                (onError ?? console.error)(error);
            },
            onExit() {
                dispose();
                onExit?.();
            },
        }, (readyPlayer) => {
            const release = game;
            game = undefined; // wasm-bindgen transfers ownership even if startup fails.
            readyPlayer.startGame(release, saveKey, media.getAudioContext, media.getMediaElement, media.playMedia);
        }, createdPlayer);
        return { dispose };
    } catch (error) {
        dispose();
        game?.free();
        player?.free();
        throw error;
    }
}

export function mountPreview(canvas, options = {}) {
    if (!WebPreview.prototype.run) {
        return Promise.reject(new Error("Source previews require a Reel runtime built with the authoring feature."));
    }
    return mountPlayer(canvas, options);
}

async function mountPlayer(canvas, options, startGame, existingPlayer) {
    const { assets = {}, locale = "en", onError = console.error, onExit, signal } = options;
    let player = existingPlayer;
    let inputs;
    try {
        signal?.throwIfAborted();
        [, inputs] = await Promise.all([
            initialize(),
            Promise.all(Object.entries(assets).map(async ([path, source]) => [
                path, await loadAsset(source, signal),
            ])),
        ]);
        signal?.throwIfAborted();
        player ??= await WebPreview.create(canvas, locale);
    } catch (error) {
        player?.free();
        throw error;
    }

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

import test from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { performance } from "node:perf_hooks";

const delay = (ms, signal) => new Promise((resolve, reject) => {
    if (signal?.aborted) {
        reject(signal.reason ?? new DOMException("Aborted", "AbortError"));
        return;
    }
    const timer = setTimeout(() => {
        signal?.removeEventListener("abort", onAbort);
        resolve();
    }, ms);
    function onAbort() {
        clearTimeout(timer);
        reject(signal.reason ?? new DOMException("Aborted", "AbortError"));
    }
    signal?.addEventListener("abort", onAbort, { once: true });
});

// Shared mutable hooks controlled by each test case for the mocked ./reel_web.js module.
const wasmMock = {
    initImpl: async () => {},
    webGameCtor: null,
    webPreviewCreate: null,
};

registerHooks({
    resolve(specifier, context, nextResolve) {
        if (specifier === "./reel_web.js") {
            return { url: "mock:reel_web", shortCircuit: true };
        }
        return nextResolve(specifier, context);
    },
    load(url, context, nextLoad) {
        if (url === "mock:reel_web") {
            return {
                format: "module",
                shortCircuit: true,
                source: `
                    export default function init() { return globalThis.__reelWasmMock.initImpl(); }
                    export class WebGame {
                        static bootFileLimit() { return 256 * 1024 * 1024; }
                        static manifestLimit() { return 32 * 1024 * 1024; }
                        constructor(prefix, fileSize, loader) {
                            return globalThis.__reelWasmMock.webGameCtor(prefix, fileSize, loader);
                        }
                    }
                    export class WebPreview {
                        static create(canvas, locale) {
                            return globalThis.__reelWasmMock.webPreviewCreate(canvas, locale);
                        }
                    }
                `,
            };
        }
        return nextLoad(url, context);
    },
});

globalThis.__reelWasmMock = wasmMock;
globalThis.ResizeObserver ??= class ResizeObserver {
    observe() {}
    disconnect() {}
};

function makeCanvas() {
    const viewTarget = new EventTarget();
    const docTarget = new EventTarget();
    const canvasTarget = new EventTarget();
    const view = {
        devicePixelRatio: 1,
        addEventListener: viewTarget.addEventListener.bind(viewTarget),
        removeEventListener: viewTarget.removeEventListener.bind(viewTarget),
        requestAnimationFrame: () => 1,
        cancelAnimationFrame() {},
    };
    const ownerDocument = {
        baseURI: "https://example.com/game/index.html",
        defaultView: view,
        hidden: false,
        hasFocus: () => true,
        activeElement: null,
        addEventListener: docTarget.addEventListener.bind(docTarget),
        removeEventListener: docTarget.removeEventListener.bind(docTarget),
    };
    return {
        ownerDocument,
        clientWidth: 640,
        clientHeight: 360,
        offsetWidth: 640,
        offsetHeight: 360,
        clientLeft: 0,
        clientTop: 0,
        tabIndex: 0,
        hasAttribute: () => true,
        removeAttribute() {},
        getBoundingClientRect: () => ({ left: 0, top: 0, width: 640, height: 360 }),
        addEventListener: canvasTarget.addEventListener.bind(canvasTarget),
        removeEventListener: canvasTarget.removeEventListener.bind(canvasTarget),
    };
}

function makeMockCache(options = {}) {
    const {
        putDelayMs = 0,
        keysDelayMs = 0,
        deleteDelayMs = 0,
        failPut = false,
    } = options;
    const entries = new Map();
    let activeDeletes = 0;
    let peakConcurrentDeletes = 0;
    let putCalls = 0;
    let keysCalls = 0;
    let deleteCalls = 0;
    const pendingOps = new Set();

    function track(promise) {
        pendingOps.add(promise);
        promise.finally(() => pendingOps.delete(promise)).catch(() => {});
        return promise;
    }

    const cache = {
        async match(key) {
            const url = typeof key === "string" ? key : key.url;
            const bytes = entries.get(url);
            return bytes ? new Response(bytes) : undefined;
        },
        put(key, response) {
            putCalls++;
            const url = typeof key === "string" ? key : key.url;
            return track((async () => {
                if (putDelayMs > 0) await delay(putDelayMs);
                if (failPut) throw new DOMException("Quota exceeded", "QuotaExceededError");
                const buf = new Uint8Array(await response.arrayBuffer());
                entries.set(url, buf);
            })());
        },
        keys() {
            keysCalls++;
            return track((async () => {
                if (keysDelayMs > 0) await delay(keysDelayMs);
                return [...entries.keys()].map((url) => ({ url }));
            })());
        },
        delete(key) {
            deleteCalls++;
            const url = typeof key === "string" ? key : key.url;
            return track((async () => {
                activeDeletes++;
                peakConcurrentDeletes = Math.max(peakConcurrentDeletes, activeDeletes);
                try {
                    if (deleteDelayMs > 0) await delay(deleteDelayMs);
                    return entries.delete(url);
                } finally {
                    activeDeletes--;
                }
            })());
        },
    };

    return {
        cache,
        entries,
        stats: () => ({ putCalls, keysCalls, deleteCalls, peakConcurrentDeletes }),
        async drain() {
            while (pendingOps.size > 0) {
                await Promise.allSettled([...pendingOps]);
                await delay(5);
            }
        },
    };
}

function rangeResponse(bytes, start, end, total) {
    const slice = bytes.subarray(start, end + 1);
    return new Response(slice, {
        status: 206,
        headers: {
            "Content-Range": `bytes ${start}-${end}/${total}`,
            "Content-Length": String(slice.length),
        },
    });
}

// Import preview.js once with our mock hooks active.
const { mountGame } = await import("./preview.js");

test("rangeLoader returns bytes immediately, evicts in parallel in background, and coordinates invalidate", async () => {
    const mockCache = makeMockCache({
        putDelayMs: 60,
        keysDelayMs: 30,
        deleteDelayMs: 25,
    });
    const basePrefix = "https://example.com/game/game.asb";
    // Pre-populate 256 entries so the next write triggers eviction down to 224 (33 deletions).
    for (let i = 0; i < 256; i++) {
        mockCache.entries.set(`${basePrefix}?reel=old${i}&start=0&length=4`, new Uint8Array([1, 2, 3, 4]));
    }

    const origCaches = globalThis.caches;
    const origFetch = globalThis.fetch;
    let capturedLoader;

    globalThis.caches = { open: async () => mockCache.cache };
    const manifestJson = JSON.stringify({ code: [16, 8], ranges: [[200, 16]] });
    const asbBytes = new Uint8Array(16).fill(0x41);
    const rpkBytes = new Uint8Array(200).fill(0x52);
    const chunkBytes = new Uint8Array([9, 8, 7, 6]);

    globalThis.fetch = async (url, init = {}) => {
        const href = String(url);
        if (href.endsWith("game.web.json")) {
            return new Response(manifestJson, { status: 200, headers: { "Content-Length": String(manifestJson.length) } });
        }
        const range = init.headers?.Range;
        const m = /^bytes=(\d+)-(\d+)$/.exec(range ?? "");
        const start = Number(m[1]);
        const end = Number(m[2]);
        if (href.endsWith("game.asb")) return rangeResponse(asbBytes, start, end, asbBytes.length);
        if (href.endsWith("game.rtp")) return rangeResponse(rpkBytes, start, end, rpkBytes.length);
        if (href.endsWith("data.rpk")) return rangeResponse(chunkBytes, start, end, chunkBytes.length);
        throw new Error(`Unexpected fetch: ${href}`);
    };

    wasmMock.initImpl = async () => {};
    wasmMock.webGameCtor = (_prefix, _size, loader) => {
        capturedLoader = loader;
        return {
            archiveNames: () => ["game.rtp"],
            setResources: async () => {},
            mediaFiles: () => new Map(),
            free() {},
        };
    };
    wasmMock.webPreviewCreate = async () => ({
        startGame() {},
        resize() {},
        focus() {},
        frame: () => false,
        free() {},
    });

    try {
        const session = await mountGame(makeCanvas(), { code: basePrefix, locale: "en" });
        assert.ok(capturedLoader, "expected rangeLoader to be passed to WebGame");

        // 1. Cache miss must return immediately without awaiting slow cache.put (60ms) or eviction (30ms + 33*25ms).
        const t0 = performance.now();
        const loaded = await capturedLoader.load(
            { file: "data.rpk", fileOffset: 0, fileSize: 4, hash: "newhash", assetOffset: 0, length: 4 },
            new AbortController().signal,
        );
        const loadMs = performance.now() - t0;
        assert.deepEqual(loaded, chunkBytes);
        assert.ok(
            loadMs < 40,
            `rangeLoader.load blocked on CacheStorage persistence/eviction (${loadMs.toFixed(1)}ms)`,
        );

        // Wait for background put + eviction to settle.
        await mockCache.drain();
        assert.equal(mockCache.entries.size, 224, "eviction should trim 257 entries down to 224");
        assert.ok(
            mockCache.stats().peakConcurrentDeletes > 1,
            `eviction deletes should run in parallel (peak=${mockCache.stats().peakConcurrentDeletes})`,
        );

        // 2. invalidate(hash) must wait for an in-flight slow cache.put and delete the written chunk.
        const corrupt = await capturedLoader.load(
            { file: "data.rpk", fileOffset: 0, fileSize: 4, hash: "corrupthash", assetOffset: 0, length: 4 },
            new AbortController().signal,
        );
        assert.deepEqual(corrupt, chunkBytes);
        await capturedLoader.invalidate("corrupthash");
        await mockCache.drain();
        const remainingCorrupt = [...mockCache.entries.keys()].filter((k) => k.includes("reel=corrupthash&"));
        assert.equal(remainingCorrupt.length, 0, "invalidate must remove chunk from in-flight cache.put");

        // Hold every write open. Reads beyond the four-slot limit must still succeed.
        const originalPut = mockCache.cache.put;
        const gate = Promise.withResolvers();
        let blocked = 0;
        mockCache.cache.put = async () => {
            blocked++;
            await gate.promise;
        };
        const loadChunk = (hash) => capturedLoader.load(
            { file: "data.rpk", fileOffset: 0, fileSize: 4, hash, assetOffset: 0, length: 4 },
            new AbortController().signal,
        );
        try {
            for (let i = 0; i < 12; i++) {
                assert.deepEqual(await loadChunk("burst" + i), chunkBytes);
            }
            assert.equal(blocked, 4);
        } finally {
            gate.resolve();
            mockCache.cache.put = originalPut;
        }
        await capturedLoader.invalidate("burst0");
        const beforeRecovery = mockCache.stats().putCalls;
        await loadChunk("recovered");
        assert.equal(mockCache.stats().putCalls, beforeRecovery + 1);
        await mockCache.drain();

        // 3. Aborted signal must throw and not schedule a cache write.
        const putsBefore = mockCache.stats().putCalls;
        const ac = new AbortController();
        ac.abort(new DOMException("Cancelled", "AbortError"));
        await assert.rejects(
            () => capturedLoader.load(
                { file: "data.rpk", fileOffset: 0, fileSize: 4, hash: "aborted", assetOffset: 0, length: 4 },
                ac.signal,
            ),
            /Cancelled|Abort/,
        );
        await mockCache.drain();
        assert.equal(mockCache.stats().putCalls, putsBefore, "aborted load must not write to cache");

        session.dispose();
    } finally {
        globalThis.caches = origCaches;
        globalThis.fetch = origFetch;
    }
});

test("rangeLoader ignores CacheStorage quota errors without rejecting load", async () => {
    const mockCache = makeMockCache({ putDelayMs: 10, failPut: true });
    const origCaches = globalThis.caches;
    const origFetch = globalThis.fetch;
    let capturedLoader;

    globalThis.caches = { open: async () => mockCache.cache };
    const manifestJson = JSON.stringify({ code: [16, 8], ranges: [[200, 16]] });
    const asbBytes = new Uint8Array(16).fill(0x41);
    const rpkBytes = new Uint8Array(200).fill(0x52);
    const chunkBytes = new Uint8Array([4, 3, 2, 1]);

    globalThis.fetch = async (url, init = {}) => {
        const href = String(url);
        if (href.endsWith("game.web.json")) {
            return new Response(manifestJson, { status: 200, headers: { "Content-Length": String(manifestJson.length) } });
        }
        const m = /^bytes=(\d+)-(\d+)$/.exec(init.headers?.Range ?? "");
        const start = Number(m[1]);
        const end = Number(m[2]);
        if (href.endsWith("game.asb")) return rangeResponse(asbBytes, start, end, asbBytes.length);
        if (href.endsWith("game.rtp")) return rangeResponse(rpkBytes, start, end, rpkBytes.length);
        if (href.endsWith("data.rpk")) return rangeResponse(chunkBytes, start, end, chunkBytes.length);
        throw new Error(`Unexpected fetch: ${href}`);
    };

    wasmMock.initImpl = async () => {};
    wasmMock.webGameCtor = (_p, _s, loader) => {
        capturedLoader = loader;
        return {
            archiveNames: () => ["game.rtp"],
            setResources: async () => {},
            mediaFiles: () => new Map(),
            free() {},
        };
    };
    wasmMock.webPreviewCreate = async () => ({
        startGame() {},
        resize() {},
        focus() {},
        frame: () => false,
        free() {},
    });

    try {
        const session = await mountGame(makeCanvas(), { code: "https://example.com/game/game.asb" });
        const bytes = await capturedLoader.load(
            { file: "data.rpk", fileOffset: 0, fileSize: 4, hash: "quotahash", assetOffset: 0, length: 4 },
            new AbortController().signal,
        );
        assert.deepEqual(bytes, chunkBytes);
        await mockCache.drain();
        assert.equal(mockCache.entries.size, 0);
        session.dispose();
    } finally {
        globalThis.caches = origCaches;
        globalThis.fetch = origFetch;
    }
});

test("mountGame overlaps WASM init, manifest, WebGPU setup, and bounded parallel archiveIndexes", async () => {
    const origCaches = globalThis.caches;
    const origFetch = globalThis.fetch;
    globalThis.caches = undefined;

    const events = [];
    const volumes = ["game.rtp", "image.rpk", "audio.rpk", "data.rpk"];
    const volData = new Map(
        volumes.map((name, idx) => {
            const buf = new Uint8Array(240);
            buf.fill(idx + 1, 0, 160); // header
            buf.fill(idx + 101, 200, 240); // 40-byte tail
            return [name, buf];
        }),
    );
    const manifestJson = JSON.stringify({
        code: [32, 16],
        ranges: volumes.map(() => [240, 40]),
    });
    const asbBytes = new Uint8Array(32).fill(0x55);

    let activeIndexFetches = 0;
    let peakIndexFetches = 0;
    let receivedIndexes = null;
    let receivedLocale = null;

    globalThis.fetch = async (url, init = {}) => {
        const href = String(url);
        if (href.endsWith("game.web.json")) {
            events.push("manifest:start");
            await delay(50, init.signal);
            events.push("manifest:end");
            return new Response(manifestJson, { status: 200, headers: { "Content-Length": String(manifestJson.length) } });
        }
        const m = /^bytes=(\d+)-(\d+)$/.exec(init.headers?.Range ?? "");
        const start = Number(m[1]);
        const end = Number(m[2]);
        if (href.endsWith("game.asb")) {
            events.push("prefix:start");
            await delay(30, init.signal);
            events.push("prefix:end");
            return rangeResponse(asbBytes, start, end, asbBytes.length);
        }
        const name = volumes.find((v) => href.endsWith(v));
        if (name) {
            activeIndexFetches++;
            peakIndexFetches = Math.max(peakIndexFetches, activeIndexFetches);
            try {
                await delay(40, init.signal);
                return rangeResponse(volData.get(name), start, end, 240);
            } finally {
                activeIndexFetches--;
            }
        }
        throw new Error(`Unexpected fetch: ${href}`);
    };

    wasmMock.initImpl = async () => {
        events.push("wasm:start");
        await delay(50);
        events.push("wasm:end");
    };
    wasmMock.webGameCtor = () => ({
        archiveNames: () => volumes,
        setResources: async (_json, indexes, _loader, locale) => {
            events.push("setResources:start");
            receivedIndexes = indexes;
            receivedLocale = locale;
            await delay(30);
            events.push("setResources:end");
        },
        mediaFiles: () => new Map(),
        free() {},
    });
    wasmMock.webPreviewCreate = async (_canvas, locale) => {
        events.push(`webgpu:start:${locale}`);
        await delay(110);
        events.push("webgpu:end");
        return {
            startGame() { events.push("startGame"); },
            resize() {},
            focus() {},
            frame: () => false,
            free() {},
        };
    };

    // Import a fresh module instance so module-level `initialization` runs wasmMock.initImpl().
    const { mountGame: freshMountGame } = await import("./preview.js?coldboot=1");

    try {
        const t0 = performance.now();
        const session = await freshMountGame(makeCanvas(), {
            code: "https://example.com/game/game.asb",
            locale: "zh-CN",
        });
        const elapsed = performance.now() - t0;

        // 1. manifest fetch started before wasm init finished.
        assert.ok(
            events.indexOf("manifest:start") < events.indexOf("wasm:end"),
            `manifest fetch must overlap with WASM init: ${events.join(", ")}`,
        );

        // 2. WebGPU setup started before prefix download and setResources finished.
        assert.ok(
            events.indexOf("webgpu:start:zh-CN") < events.indexOf("prefix:start"),
            `WebPreview.create must start before prefix download: ${events.join(", ")}`,
        );

        // 3. archiveIndexes fetched multiple volumes in parallel (bounded <= 6) and preserved exact order.
        assert.ok(
            peakIndexFetches > 2 && peakIndexFetches <= 6,
            `expected bounded parallel archive index fetches (peak=${peakIndexFetches})`,
        );
        assert.equal(receivedIndexes.length, volumes.length);
        for (let i = 0; i < volumes.length; i++) {
            assert.equal(receivedIndexes[i].length, 200);
            assert.equal(receivedIndexes[i][0], i + 1, `volume ${i} header mismatch`);
            assert.equal(receivedIndexes[i][160], i + 101, `volume ${i} tail mismatch`);
        }

        // 4. activeLocale passed to setResources.
        assert.equal(receivedLocale, "zh-CN");

        // 5. Total overlapped boot time must beat serial baseline (50+50+30+160+30+110 = 430ms).
        assert.ok(
            elapsed < 340,
            `overlapped boot took too long (${elapsed.toFixed(1)}ms vs ~430ms serial)`,
        );

        session.dispose();
    } finally {
        globalThis.caches = origCaches;
        globalThis.fetch = origFetch;
    }
});

test("aborting mountGame during overlapped stages cancels fetches and frees WebGame and WebPreview", async () => {
    const origCaches = globalThis.caches;
    const origFetch = globalThis.fetch;
    globalThis.caches = undefined;

    let gameFreed = 0;
    let playerFreed = 0;
    let abortedIndexFetches = 0;
    let resolvePlayer;
    const ac = new AbortController();

    const manifestJson = JSON.stringify({ code: [16, 8], ranges: [[240, 40], [240, 40]] });
    const asbBytes = new Uint8Array(16).fill(0x55);

    globalThis.fetch = async (url, init = {}) => {
        const href = String(url);
        if (href.endsWith("game.web.json")) {
            return new Response(manifestJson, { status: 200, headers: { "Content-Length": String(manifestJson.length) } });
        }
        if (href.endsWith("game.asb")) {
            return rangeResponse(asbBytes, 0, 7, 16);
        }
        // Hold index fetches open until aborted.
        try {
            await delay(500, init.signal);
            throw new Error("should have been aborted");
        } catch (err) {
            abortedIndexFetches++;
            throw err;
        }
    };

    wasmMock.initImpl = async () => {};
    wasmMock.webGameCtor = () => ({
        archiveNames: () => ["game.rtp", "data.rpk"],
        setResources: async () => {},
        mediaFiles: () => new Map(),
        free() { gameFreed++; },
    });
    wasmMock.webPreviewCreate = () => new Promise((resolve) => {
        resolvePlayer = () => resolve({
            startGame() {},
            resize() {},
            focus() {},
            frame: () => false,
            free() { playerFreed++; },
        });
    });

    try {
        const boot = mountGame(makeCanvas(), {
            code: "https://example.com/game/game.asb",
            signal: ac.signal,
        });
        await delay(30);
        ac.abort(new DOMException("User navigated away", "AbortError"));
        await assert.rejects(() => boot, /User navigated away|Abort/);

        assert.equal(gameFreed, 1, "WebGame must be freed on abort");
        assert.ok(abortedIndexFetches > 0, "in-flight archive index fetches must be aborted");

        // Even when WebPreview.create resolves AFTER abort, it must immediately be freed.
        resolvePlayer();
        await delay(10);
        assert.equal(playerFreed, 1, "late-resolving WebPreview must be freed without leaking");
    } finally {
        globalThis.caches = origCaches;
        globalThis.fetch = origFetch;
    }
});

/** Binary data or a URL resolved from the embedding page. */
export type PreviewAsset = Uint8Array | URL | string;

export interface PreviewOptions {
    /** Asset input keyed by the same paths used in Aside source. */
    assets?: Record<string, PreviewAsset>;
    locale?: string;
    /** Reports asynchronous playback failures. */
    onError?: (error: unknown) => void;
    /** Aborting cancels loading and disposes the preview. */
    signal?: AbortSignal;
}

export interface SourcePosition {
    line: number;
    utf16Column: number;
    byteOffset: number;
}

export type PreviewResult =
    | { status: "running" }
    | { status: "compile_error"; diagnostics: PreviewDiagnostic[] }
    | { status: "runtime_error"; message: string };

export interface PreviewDiagnostic {
    source: string;
    code: string;
    message: string;
    start: SourcePosition | null;
    end: SourcePosition | null;
}

export interface Preview {
    /** Compiles the supplied src/main.aside and starts a fresh session on success. */
    run(source: string): PreviewResult;
    /** Supplies or replaces an asset before the next run. */
    setAsset(path: string, source: PreviewAsset): Promise<void>;
    dispose(): void;
}

/** Mounts a browser player on a canvas whose display size is controlled by CSS. */
export function mountPreview(canvas: HTMLCanvasElement, options?: PreviewOptions): Promise<Preview>;

/** Options for an exported web release. */
export interface GameOptions {
    /** URL of the ASB. Defaults to game.asb next to the page. */
    code?: URL | string;
    locale?: string;
    /** Stable per-game identity. Defaults to the ASB URL without query or fragment. */
    saveKey?: string;
    /** Reports cumulative ASB, RTP and RPK bytes, excluding runtime downloads. */
    onProgress?: (loadedBytes: number) => void;
    /** Show a prompt while the browser requires a tap or key press to start audio. */
    onAudioBlocked?: (blocked: boolean) => void;
    /** Called when the game exits normally, excluding disposal and cancellation. */
    onExit?: () => void;
    /** Reports errors after startup. Loading errors reject mountGame. */
    onError?: (error: unknown) => void;
    /** Aborting cancels outstanding downloads and disposes the player. */
    signal?: AbortSignal;
}

/** Start a compiled web release on a browser-owned WebGPU canvas. */
export function mountGame(
    canvas: HTMLCanvasElement,
    options?: GameOptions,
): Promise<{ dispose(): void }>;

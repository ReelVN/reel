//! Headless UI/stage rendering and layout-tree inspection command (`reel render`).
use crate::{commands, failure, output_label, report_json, source};
use aside_vm::bytecode::FunctionId;
use image::ImageEncoder;
use reel_cli::project;
use reel_engine::aside::source::CompiledStory;
use reel_player::{
    assets::{AssetOptions, Assets},
    headless::{HeadlessError, HeadlessOptions, RenderBackendKind, render_story},
};
use serde_json::json;
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::Arc,
};

const FALLBACK_FONT: &[u8] = include_bytes!(
    "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
);

pub(super) fn run(args: commands::Render) -> io::Result<u8> {
    let json_format = args.format.json();
    if args.screenshot.is_none() && args.dump_tree.is_none() {
        failure(
            json_format,
            "usage",
            None,
            "reel render requires at least one output: --screenshot <PATH.png> or --dump-tree <PATH.json>",
        )?;
        return Ok(2);
    }

    let entry = normalize_entry(args.entry.as_deref());
    let loaded = match project::load_entry_with_progress(&args.project, &entry, &mut |_| {}) {
        Ok(loaded) => loaded,
        Err(error) => return source::load_error(json_format, error),
    };
    let checked = match loaded.check_with_progress(&args.resource_target, &mut |_| {}) {
        Ok(checked) => checked,
        Err(error) => {
            source::source_error(json_format, loaded.sources(), error)?;
            return Ok(1);
        }
    };
    let entry_id = match reel_cli::resolve_entry(&checked, &entry) {
        Ok(id) => id,
        Err(error) => {
            source::source_error(json_format, loaded.sources(), error)?;
            return Ok(1);
        }
    };

    let story = CompiledStory {
        program: checked.compilation.program,
        initializer: checked.compilation.initializer,
        entry: FunctionId(entry_id),
        effects: checked.effects,
    };
    let assets = Assets::directory(
        AssetOptions::default(),
        args.resource_target.clone().directory(loaded.assets()),
    );
    let options = HeadlessOptions {
        size: args.size,
        settle_frames: args.frames,
        capture_pixels: args.screenshot.is_some(),
        dump_tree: args.dump_tree.is_some(),
        fallback_font: Some(FALLBACK_FONT.to_vec()),
        ..HeadlessOptions::default()
    };

    let rendered = match render_story(story, assets, Arc::default(), &options) {
        Ok(result) => result,
        Err(error) => {
            let stage = match error {
                HeadlessError::InvalidOption(_) => "usage",
                HeadlessError::RuntimeFault(_) => "runtime",
                HeadlessError::Asset(_) => "asset",
                HeadlessError::Setup(_) | HeadlessError::Render(_) => "render",
            };
            let code = if matches!(error, HeadlessError::InvalidOption(_)) {
                2
            } else {
                1
            };
            failure(json_format, stage, Some(&entry), &error.to_string())?;
            return Ok(code);
        }
    };

    if let (Some(path), Some(pixels)) = (args.screenshot.as_deref(), rendered.pixels.as_ref())
        && let Err(error) = write_png(path, pixels.size, &pixels.rgba)
    {
        failure(json_format, "output", path.to_str(), &error.to_string())?;
        return Ok(2);
    }

    let tree_to_stdout = args
        .dump_tree
        .as_deref()
        .is_some_and(|path| path == Path::new("-"));

    if let (Some(path), Some(tree)) = (args.dump_tree.as_deref(), rendered.tree.as_ref()) {
        let mut bytes = serde_json::to_vec_pretty(tree).map_err(io::Error::other)?;
        bytes.push(b'\n');
        if tree_to_stdout {
            let mut stdout = io::stdout().lock();
            stdout.write_all(&bytes)?;
            stdout.flush()?;
        } else if let Err(error) = write_bytes(path, &bytes) {
            failure(json_format, "output", path.to_str(), &error.to_string())?;
            return Ok(2);
        }
    }

    if !tree_to_stdout {
        let backend_name = match rendered.backend {
            RenderBackendKind::Gpu => "gpu",
            RenderBackendKind::Software => "software",
        };
        if json_format {
            report_json(&json!({
                "schema_version": 1,
                "status": "rendered",
                "entry": entry,
                "size": {
                    "width": rendered.size[0],
                    "height": rendered.size[1],
                },
                "frames": rendered.frames_rendered,
                "backend": backend_name,
                "screenshot": args.screenshot.as_deref().and_then(Path::to_str),
                "tree": args.dump_tree.as_deref().and_then(Path::to_str),
            }))?;
        } else {
            let mut stdout = io::stdout().lock();
            writeln!(
                stdout,
                "Rendered {entry} ({}x{}, {} frame(s), {backend_name})",
                rendered.size[0], rendered.size[1], rendered.frames_rendered
            )?;
            if let Some(path) = args.screenshot.as_deref() {
                writeln!(stdout, "  screenshot: {}", output_label(path))?;
            }
            if let Some(path) = args.dump_tree.as_deref() {
                writeln!(stdout, "  tree: {}", output_label(path))?;
            }
        }
    }

    Ok(0)
}

fn normalize_entry(entry: Option<&str>) -> String {
    match entry {
        None => project::ENTRY.to_owned(),
        Some(name) if name.contains("::") => name.to_owned(),
        Some(name) => format!("main::{name}"),
    }
}

fn write_png(path: &Path, size: [u32; 2], rgba: &[u8]) -> io::Result<()> {
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(rgba, size[0], size[1], image::ExtendedColorType::Rgba8)
        .map_err(io::Error::other)?;
    write_bytes(path, &encoded)
}

fn write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    reel_storage::publish(path, true, |file| file.write_all(bytes)).map(|_| ())
}

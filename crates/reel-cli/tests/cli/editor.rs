//! Exercise the shipped editor against author buffers and the same project as a build.
#[path = "../../../aside-lsp/tests/support/stdio.rs"]
mod support;

use serde_json::{Value, json};
use std::{fmt::Write as _, path::Path, process::Command};
use support::Server;

fn start() -> (Server, Value) {
    let exe = std::env::var_os("REEL_LSP_EXECUTABLE")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_reel-lsp").into());
    let mut s = Server::start(Command::new(exe).args(["--target", "vita"]));
    let init=s.request(1,"initialize",json!({"capabilities":{"textDocument":{"signatureHelp":{"signatureInformation":{"documentationFormat":["markdown"]}}}}}));
    s.notify("initialized", json!({}));
    (s, init)
}
fn open(s: &mut Server, uri: &str, text: &str) {
    s.notify(
        "textDocument/didOpen",
        json!({"textDocument":{"uri":uri,"languageId":"aside","version":1,"text":text}}),
    );
}
fn edit(s: &mut Server, uri: &str, text: &str, version: i32) {
    s.notify(
        "textDocument/didChange",
        json!({"textDocument":{"uri":uri,"version":version},"contentChanges":[{"text":text}]}),
    );
}
fn position(before: &str) -> Value {
    json!({"line":before.matches('\n').count(),"character":before.rsplit('\n').next().unwrap().encode_utf16().count()})
}
fn range(text: &str, start: usize, end: usize) -> Value {
    json!({"start":position(&text[..start]),"end":position(&text[..end])})
}
fn at(uri: &str, source: &str, needle: &str, end: bool) -> Value {
    let n = source
        .find(needle)
        .unwrap_or_else(|| panic!("missing {needle}"))
        + if end { needle.len() } else { 0 };
    json!({"textDocument":{"uri":uri},"position":position(&source[..n])})
}

fn file_uri(path: &Path) -> String {
    let path = path.to_str().unwrap().replace('\\', "/");
    let mut uri = String::from(if path.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:-._~!".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").unwrap();
        }
    }
    uri
}

#[test]
fn target_calls_use_the_builds_module_and_span_even_for_unsaved_imports() {
    use aside_compiler::semantic::SourceModule;
    let fixture = tempfile::tempdir().unwrap();
    let src = fixture.path().join("作品 with spaces/src");
    std::fs::create_dir_all(&src).unwrap();
    let good = "pub fn shade(pixel){ (1.0,0.0,0.0,1.0) }";
    let bad = "pub fn shade(pixel){ /* 雨😀 */ await delay(1.0).run(); (1.0,0.0,0.0,1.0) }";
    let main = r#"use game::shader::shade;
fn main(){
    if build.target == "windows" { audio.play("声",group:"music",skip:"omit"); effect(shade); }
}"#;
    let audio = main.replace("windows", "vita");
    let shader = audio.replace("music", "voice");
    let main_uri = file_uri(&src.join("main.aside"));
    let shader_uri = file_uri(&src.join("shader.aside"));
    std::fs::write(src.join("main.aside"), &shader).unwrap();
    std::fs::write(src.join("shader.aside"), good).unwrap();
    let check = |entry: &str, import: &str| {
        let inputs = [("shader", import), ("main", entry)].map(|(name, text)| SourceModule {
            canonical_path: format!("game::{name}"),
            source_path: Some(format!("src/{name}.aside")),
            version: "1".into(),
            source: text.into(),
        });
        reel_cli::check_sources_with_progress(&inputs, &Default::default(), "vita", &mut |_| {})
    };
    let (mut server, _) = start();
    open(&mut server, &shader_uri, bad);
    let issue = errors(&server, &shader_uri, 1);
    assert_eq!(issue.len(), 1, "{issue:?}");
    assert!(
        issue[0]["message"]
            .as_str()
            .unwrap()
            .contains("cannot wait")
    );
    let ordinary = file_uri(&src.join("other.aside"));
    open(
        &mut server,
        &ordinary,
        "use game::shader::shade; fn draw(p){shade(p)}",
    );
    assert_eq!(errors(&server, &shader_uri, 1), issue);
    open(&mut server, &main_uri, main);
    assert!(check(main, bad).unwrap().effects.is_empty());
    assert!(errors(&server, &main_uri, 1).is_empty());
    assert!(errors(&server, &shader_uri, 1).is_empty());
    for (version, entry, name, text, expected) in [
        (2, audio.as_str(), "main", audio.as_str(), "voice"),
        (3, shader.as_str(), "shader", bad, "cannot wait"),
    ] {
        edit(&mut server, &main_uri, entry, version);
        let failure = check(entry, bad).err().unwrap();
        let first = &failure.diagnostics[0];
        assert_eq!(
            first.source.as_deref(),
            Some(format!("src/{name}.aside").as_str())
        );
        let d = &first.diagnostic;
        assert!(d.message.contains(expected), "{d:?}");
        let span = aside_compiler::byte_range(d.range);
        let main_errors = errors(&server, &main_uri, version);
        let shader_errors = errors(&server, &shader_uri, 1);
        let actual = if name == "main" {
            main_errors
        } else {
            shader_errors
        };
        assert_eq!(actual.len(), 1, "{actual:?}");
        assert_eq!(actual[0]["message"], d.message);
        assert_eq!(actual[0]["code"], d.code.as_str());
        assert_eq!(actual[0]["range"], range(text, span.start, span.end));
    }
    edit(&mut server, &shader_uri, good, 2);
    assert!(errors(&server, &shader_uri, 2).is_empty());
    let effects = check(&shader, good).unwrap().effects;
    let mut bindings = effects.bindings();
    assert_eq!(bindings.len(), 1);
    assert_eq!(
        &*effects
            .origin(bindings.next().unwrap().definition.id)
            .unwrap()
            .function,
        "game::shader::shade"
    );
    server.stop();
}

fn errors(server: &Server, uri: &str, version: i32) -> Vec<Value> {
    server
        .diagnostics(uri, version)
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["severity"] == 1)
        .cloned()
        .collect()
}

#[test]
fn resource_literal_completion_and_diagnostics_use_selected_project_target() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let source = r#"use reel::image as picture;
use reel::build::target;
fn main() {
    if target == "vita" {
        let cover = picture("art/cov");
        game.configure(fonts: ["font/bod"]);
        let skin = image_skin(cover, "art/base.png", pressed: "art/pus",
            highlight: {source: "art/sel"});
        let strip = image_strip(sources: ["art/base.png", "art/str"], width: 256, height: 512);
        let music = audio.play("audio/start.ogg");
        audio.queue(source: "audio/loo", activity: music);
    } else {
        let cover = picture("art/windows.png");
    }
    let unrelated = "art/co";
}
"#;
    for (file, bytes) in [
        ("src/main.aside", source),
        ("resources/@vita/art/cover.png", "vita"),
        ("resources/@vita/art/base.png", "base"),
        ("resources/@vita/art/strip.png", "vita"),
        ("resources/@vita/art/push.png", "vita"),
        ("resources/@vita/art/selected.png", "selected"),
        ("resources/audio/start.ogg", "start"),
        ("resources/audio/loop.ogg", "loop"),
        ("resources/@windows/art/cover-windows.png", "windows"),
        ("resources/Art/cover-other-case.png", "different folder"),
        ("resources/font/body.ttf", "font"),
    ] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let (mut s, _) = start();
    let uri = file_uri(&root.join("src/main.aside"));
    open(&mut s, &uri, source);
    let warnings = s.diagnostics(&uri, 1);
    let warnings = warnings.as_array().unwrap();
    assert_eq!(warnings.len(), 6, "{warnings:?}");
    assert!(warnings.iter().all(|warning| warning["severity"] == 2));
    for (id, prefix, completion) in [
        (2, "art/cov", Some("art/cover.png")),
        (3, "font/bod", Some("font/body.ttf")),
        (4, "let unrelated = \"art/co", None),
        (5, "art/pus", Some("art/push.png")),
        (6, "art/sel", Some("art/selected.png")),
        (7, "audio/loo", Some("audio/loop.ogg")),
        (8, "art/str", Some("art/strip.png")),
    ] {
        let items = s.request(
            id,
            "textDocument/completion",
            at(&uri, source, prefix, true),
        );
        let items = items.as_array().unwrap();
        if let Some(completion) = completion {
            assert_eq!(items.len(), 1, "{items:?}");
            assert_eq!(items[0]["label"], completion);
            assert_eq!(items[0]["textEdit"]["newText"], format!("{completion:?}"));
            let literal = format!("{prefix:?}");
            let offset = source.find(&literal).unwrap();
            assert_eq!(
                items[0]["textEdit"]["range"],
                range(source, offset, offset + literal.len())
            );
        } else {
            assert!(items.is_empty(), "{items:?}");
        }
    }
    let asset = root.join("resources/@vita/art/cov");
    #[cfg(windows)]
    let asset_uri = file_uri(&root.join("RESOURCES/@VITA/ART/COV"));
    #[cfg(not(windows))]
    let asset_uri = file_uri(&asset);
    let mut notify = |kind| {
        s.notify(
            "workspace/didChangeWatchedFiles",
            json!({"changes":[{"uri":asset_uri,"type":kind}]}),
        );
        s.diagnostics(&uri, 1)
    };
    std::fs::write(&asset, "new resource").unwrap();
    let warnings = notify(1);
    assert_eq!(warnings.as_array().unwrap().len(), 5);
    assert!(!warnings.to_string().contains("art/cov") && warnings.to_string().contains("font/bod"));
    std::fs::remove_file(&asset).unwrap();
    assert_eq!(notify(3).as_array().unwrap().len(), 6);
    s.stop();
}

#[test]
fn unsaved_imports_use_the_project_root_and_refresh_the_inferred_type() {
    let project = tempfile::tempdir().unwrap();
    let src = project.path().join("src");
    std::fs::create_dir_all(src.join("ui")).unwrap();
    let path = src.join("ui/title.aside");
    let title = file_uri(&path);
    let main = file_uri(&src.join("main.aside"));
    let code = "use game::ui::title::label;\nfn main()->string{ label() }";
    let original = "pub fn label()->string{ \"雪\" }";
    std::fs::write(&path, original).unwrap();
    std::fs::write(src.join("main.aside"), code).unwrap();
    let (mut s, _) = start();
    open(&mut s, &main, code);
    assert_eq!(s.diagnostics(&main, 1), json!([]));
    let def = s.request(
        2,
        "textDocument/definition",
        at(&main, code, "label()", false),
    );
    assert!(def["uri"].as_str().unwrap().eq_ignore_ascii_case(&title));
    let root = s.request(3, "textDocument/definition", at(&main, code, "ui::", false));
    let doc = s.request(4, "aside/nativeDocument", json!({"uri":root["uri"]}));
    assert!(
        doc["text"]
            .as_str()
            .unwrap()
            .contains("use game::ui::title;")
    );
    open(&mut s, &title, "pub fn label()->int{42}");
    assert!(!errors(&s, &main, 1).is_empty());
    s.notify(
        "textDocument/didClose",
        json!({"textDocument":{"uri":title}}),
    );
    assert!(errors(&s, &main, 1).is_empty());
    s.stop();
}

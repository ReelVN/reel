//! Exercise the shipped editor against author buffers and the same project as a build.
#[path = "../../aside-lsp/tests/support/stdio.rs"]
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
    assert_eq!(warnings.len(), 5, "{warnings:?}");
    assert!(warnings.iter().all(|warning| warning["severity"] == 2));
    for (id, prefix, completion) in [
        (2, "art/cov", Some("art/cover.png")),
        (3, "font/bod", Some("font/body.ttf")),
        (4, "let unrelated = \"art/co", None),
        (5, "art/pus", Some("art/push.png")),
        (6, "art/sel", Some("art/selected.png")),
        (7, "audio/loo", Some("audio/loop.ogg")),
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
    assert_eq!(warnings.as_array().unwrap().len(), 4);
    assert!(!warnings.to_string().contains("art/cov") && warnings.to_string().contains("font/bod"));
    std::fs::remove_file(&asset).unwrap();
    assert_eq!(notify(3).as_array().unwrap().len(), 5);
    s.stop();
}

#[test]
fn chains_keep_concrete_types_declarations_and_parameter_help() {
    let uri = "untitled:reel.aside";
    let source = r##"use std::math::{sin,curve};
use std::random;
use reel::video;
use reel::types::{Node,ParticlesNode};
fn parts()->dict { {body:text("Title"),names:["one","two"]} }
fn spray(node:Node) {
    if node is ParticlesNode {spawn(||{emit(node,burst:1);let seed=node.seed;},owner:node);}
}
fn main(){
    let label=text("雪😀").with(font_size:24,x:4);
    let request=stage.geometry(label);
    let geometry=await request;
    let width=geometry.bounds.width;
    let endpoint=geometry.text_end;
    let transform=geometry.transform.tx;
    let caret=geometry.reveal_caret;
    let typed=text_input(password:true);
    typed.with(password:false);
    let same:TextInputNode=typed.select_bytes(0,focus:1).select_all().undo().redo();
    let anchor=same.selection_anchor;
    let panel=parts();
    let caption=panel.names[0];
    panel.body.with(opacity:0.5);
    let menu=popup().with(offset:4);
    let reading_state=game.reading().set_auto(true,delay:3).pause(false).set_skip(false).clear_history(keep_last:10);
    let plan=repeat(sequence(delay(0.1),tween(label,x:12,duration:0.2)),times:2);
    plan.run(paused:true).pause().resume().stop();
    narrator("A",wait:false).revealed().append("tail",wait:false).wait();
    let items=[{id:1,label:"track"}];
    let rows=list(build:|row|text(row.value.label),items:||items,key:|item|item.id,virtual:true);
    rows.scroll_to(1);
    let rng=random(seed:42);
    rng.int(min:0,max:10);
    let path=curve([{time:0,value:0},{time:1,value:10}]);
    path.sample(time:0.25);
    let clip=video("clip.mp4");
    let playing=clip.play();
    playing.seek(1);
    let peak:float=playing.level();
    let volume=sin(0.5);
    caption;
}"##;
    let (mut server, hello) = start();
    open(&mut server, uri, source);
    assert_eq!(server.diagnostics(uri, 1), json!([]));
    let tokens = server.request(
        2,
        "textDocument/semanticTokens/full",
        json!({"textDocument":{"uri":uri}}),
    );
    let (mut line, mut col) = (0, 0);
    let mut methods = vec![];
    for tok in tokens["data"].as_array().unwrap().chunks_exact(5) {
        let delta = tok[0].as_u64().unwrap();
        line += delta;
        col = if delta == 0 { col } else { 0 } + tok[1].as_u64().unwrap();
        let kind = tok[3].as_u64().unwrap() as usize;
        if hello["capabilities"]["semanticTokensProvider"]["legend"]["tokenTypes"][kind] == "method"
        {
            methods.push(json!({"line":line,"character":col}));
        }
    }
    for (call, ty) in [
        ("with(font_size", "TextNode"),
        ("with(opacity", "TextNode"),
        ("with(offset", "PopupNode"),
        ("with(password", "TextInputNode"),
        ("select_all(", "TextInputNode"),
        ("undo(", "TextInputNode"),
        ("pause(false", "Reading"),
        ("clear_history(", "Reading"),
        ("run(paused", "Activity"),
        ("pause().", "Activity"),
        ("stop();", "Activity"),
        ("append(", "Speech"),
        ("wait();", "Speech"),
        ("scroll_to(", "Presentation"),
        ("int(min", "int"),
        ("sample(time", "float"),
        ("level(", "float"),
    ] {
        let name = call.split_once('(').unwrap().0;
        let q = at(uri, source, call, false);
        assert!(methods.contains(&q["position"]), "{call}");
        let hover = server.request(3, "textDocument/hover", q.clone());
        let signature = hover["contents"]["value"]
            .as_str()
            .unwrap()
            .split("\n```")
            .next()
            .unwrap();
        assert!(
            signature.contains(&format!("fn {name}(")) && signature.ends_with(ty),
            "{call} {signature}"
        );
        let def = server.request(4, "textDocument/definition", q);
        assert!(
            def["uri"].as_str().unwrap().starts_with("aside-native://"),
            "{def}"
        );
        let doc = server.request(5, "aside/nativeDocument", json!({"uri":def["uri"]}));
        let first = def["range"]["start"]["line"].as_u64().unwrap() as usize;
        let mut lines = doc["text"].as_str().unwrap().lines().skip(first);
        assert!(
            lines
                .clone()
                .next()
                .unwrap()
                .contains(&format!("fn {name}("))
        );
        assert!(
            lines
                .find(|l| l.ends_with(';'))
                .unwrap()
                .ends_with(&format!("{ty};")),
            "{call}"
        );
    }
    for (needle, expected) in [
        ("caption;", "caption: string"),
        ("node.seed", "ParticlesNode"),
        ("request;", "GeometryRequest"),
        ("bounds.width", "Bounds"),
        ("text_end;", "Point | null"),
        ("transform.tx", "Transform"),
        ("reveal_caret;", "Bounds | null"),
        ("std::math", "use std"),
        ("math::{", "use std::math"),
    ] {
        let hover = server.request(6, "textDocument/hover", at(uri, source, needle, false));
        assert!(
            hover["contents"]["value"]
                .as_str()
                .is_some_and(|s| s.contains(expected)),
            "{needle}: {hover}"
        );
    }
    for (after, label) in [
        ("item.id", "label"),
        ("row.value", "index"),
        ("row.value.label", "id"),
        ("same.", "can_redo"),
        ("typed.", "select_bytes"),
        ("rows.", "scroll_to"),
        ("node.", "seed"),
        ("playing.", "position"),
    ] {
        let items = server.request(7, "textDocument/completion", at(uri, source, after, true));
        assert!(
            items
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["label"] == label),
            "{after} {label}"
        );
    }
    for (param, expected) in [
        ("password:true", "password:"),
        ("password:false", "password?:"),
    ] {
        let help = server.request(
            8,
            "textDocument/signatureHelp",
            at(uri, source, param, false),
        );
        let arg = &help["signatures"][0]["parameters"]
            [help["activeParameter"].as_u64().unwrap() as usize];
        assert!(
            arg["label"].as_str().unwrap().starts_with(expected),
            "{arg}"
        );
        assert!(
            arg["documentation"]
                .to_string()
                .contains("Display one bullet per Unicode grapheme")
        );
    }
    edit(
        &mut server,
        uri,
        &source.replace(
            "let anchor=same.selection_anchor;",
            "same.selection_anchor=1;",
        ),
        2,
    );
    assert!(!errors(&server, uri, 2).is_empty());
    server.stop();
}

#[test]
fn registered_native_choices_complete_inside_named_and_positional_strings() {
    let source = r#"fn main() {
        let node = stack(blend: "overlay");
        let _ = text("Hello", writing_mode: "vertical-rl", text_fit: "shrink");
        let _ = text_input(writing_mode: "horizontal-tb");
        let _ = popup(placement: "bottom-start");
        let _ = scroll(axis: "vertical", overscroll: "clamp");
        let _ = image("art.png", fit: "contain", sampling: "linear");
        tween(node, x: 5, easing: "linear");
        stage.transition(|| {}, easing: "sine_in");
        audio.play("bell.opus", group: "effects");
        audio.group_volume("music", 0.7);
    }"#;
    let uri = "untitled:choices.aside";
    let (mut server, _) = start();
    open(&mut server, uri, source);
    assert_eq!(server.diagnostics(uri, 1), json!([]));
    for (index, (needle, required, excluded)) in [
        ("blend: \"over", "linear_burn", None),
        ("writing_mode: \"vertical-", "vertical-lr", None),
        ("text_fit: \"shr", "wrap_shrink", None),
        (
            "writing_mode: \"horizontal-",
            "horizontal-tb",
            Some("vertical-rl"),
        ),
        ("placement: \"bottom-", "top-end", None),
        ("axis: \"ver", "both", None),
        ("overscroll: \"cla", "bounce", None),
        ("fit: \"con", "cover", None),
        ("sampling: \"li", "nearest", None),
        ("easing: \"li", "quad_in", None),
        ("easing: \"sine", "elastic_in_out", None),
        ("group: \"eff", "voice", Some("master")),
        ("group_volume(\"mu", "master", None),
    ]
    .into_iter()
    .enumerate()
    {
        let result = server.request(
            index as i32 + 2,
            "textDocument/completion",
            at(uri, source, needle, true),
        );
        let items = result["items"]
            .as_array()
            .or_else(|| result.as_array())
            .unwrap();
        let has = |word: &str| {
            items
                .iter()
                .any(|item| item["label"] == format!("{word:?}"))
        };
        assert!(has(required), "{needle}: {result}");
        assert!(excluded.is_none_or(|word| !has(word)), "{needle}: {result}");
    }
    for (i, text) in ["tex", "fn main(){let label=tex"].iter().enumerate() {
        edit(&mut server, uri, text, i as i32 + 2);
        let items = server.request(30, "textDocument/completion", at(uri, text, "tex", true));
        assert!(
            items
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["label"] == "text")
        );
    }
    server.stop();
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

#[test]
fn registered_services_point_to_real_declarations() {
    let api = reel_engine::aside::source::api();
    let context = reel_editor::host_context(api);
    for doc in &context.documents {
        assert!(
            doc.references
                .windows(2)
                .all(|pair| pair[0].range.end() <= pair[1].range.start())
        );
    }
    for module in &api.modules {
        let root = context
            .declarations
            .iter()
            .find(|d| d.reference.module == module.canonical_path && d.reference.export.is_none())
            .unwrap();
        let target = root.definition.as_ref().unwrap();
        assert!(context.documents.iter().any(|d| d.uri == target.uri));
    }
}
#[test]
fn service_signatures_validate_known_inputs_and_preserve_dynamic_font_and_data_forms() {
    for fonts in [
        "null",
        "\"font.ttf\"",
        "[\"font.ttf\"]",
        "(\"font.ttf\", \"fallback.ttf\")",
    ] {
        let source = format!(
            "fn main(){{game.configure(title:null,width:960,height:540,text_speed:30,fonts:{fonts});}}"
        );
        reel_engine::aside::source::compile_story(&source, "game::main", 1, "main").unwrap();
    }
    let source = "fn main(){game.reading().set_auto(enabled:true,delay:1,condition:derive(||true));game.reading().set_skip(false);game.reading().pause(false);let operation=saves.save(\"slot\",title:\"Saved\",thumbnail:null);operation.status;operation.error;let copied=saves.copy(source:\"slot\",destination:\"backup\");copied.status;copied.error;let data=persistent.read(\"key\",default:0);persistent.write(\"key\",{value:1});stage.transition(||null);}";
    reel_engine::aside::source::compile_story(source, "game::main", 1, "main").unwrap();
    for body in [
        "game.configure(title:12);",
        "game.configure(width:1.5);",
        "game.reading().set_auto(enabled:1);",
        "saves.save(1);",
        "saves.save(\"slot\").restored;",
        "saves.copy(1,\"backup\");",
        "saves.copy(\"slot\",1);",
        "persistent.read(1);",
        "stage.transition(1);",
    ] {
        let source = format!("fn main(){{{body}}}");
        assert!(
            matches!(
                reel_engine::aside::source::compile_story(&source, "game::main", 1, "main"),
                Err(reel_engine::aside::source::SourceError::Analysis(_))
            ),
            "expected a source type diagnostic for {body}"
        );
    }
}

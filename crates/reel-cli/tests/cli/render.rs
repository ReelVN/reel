//! Integration tests for the headless `reel render` CLI command.
use crate::support::cli::{command, json_report, success, write};
use std::fs;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn create_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "src/main.aside",
        r##"
fn main() {
    stage.replace(
        stack(width: 640, height: 360, background: "#101820") {
            text("Main Title", x: 24, y: 24, font_size: 32, color: "#ffffff");
        }
    );
}

fn cg_page() {
    stage.replace(
        stack(width: 640, height: 360, background: "#1b2838") {
            text("CG Gallery", x: 32, y: 24, font_size: 32, color: "#ffd596");
            column(x: 32, y: 96, gap: 12) {
                button("Scene 1", width: 200, height: 48);
                button("Scene 2", width: 200, height: 48);
            }
        }
    );
}

fn faulty_page() {
    let zero = 0;
    let _ = 1 / zero;
}
"##,
    );
    dir
}

#[test]
fn render_headless_secondary_entry_writes_valid_png_and_layout_tree() {
    let dir = create_project();
    let screenshot = dir.path().join("out.png");
    let tree_path = dir.path().join("tree.json");

    let output = command(
        dir.path(),
        &[
            "render",
            "--headless",
            "--entry",
            "cg_page",
            "--size",
            "640x360",
            "--screenshot",
            screenshot.to_str().unwrap(),
            "--dump-tree",
            tree_path.to_str().unwrap(),
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let png_bytes = fs::read(&screenshot).expect("screenshot file created");
    assert!(
        png_bytes.starts_with(PNG_SIGNATURE),
        "screenshot must begin with valid PNG signature"
    );
    let decoded = image::load_from_memory(&png_bytes)
        .expect("valid PNG image")
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (640, 360));
    // Verify the stack background color (#1b2838) is rendered.
    assert_eq!(decoded.get_pixel(0, 0).0, [0x1b, 0x28, 0x38, 0xff]);

    let tree_bytes = fs::read(&tree_path).expect("tree JSON file created");
    let tree: serde_json::Value = serde_json::from_slice(&tree_bytes).expect("valid JSON tree");
    assert_eq!(tree["viewport"]["width"], 640);
    assert_eq!(tree["viewport"]["height"], 360);

    let root = &tree["root"];
    assert_eq!(root["kind"], "stack");
    assert_eq!(root["visible"], true);
    assert_eq!(root["bounds"]["width"], 640.0);
    assert_eq!(root["bounds"]["height"], 360.0);

    let children = root["children"].as_array().expect("root children");
    assert_eq!(children.len(), 2);
    assert_eq!(children[0]["kind"], "text");
    assert_eq!(children[0]["text"], "CG Gallery");
    assert!(children[0]["bounds"]["width"].as_f64().unwrap() > 0.0);
    assert!(children[0]["bounds"]["height"].as_f64().unwrap() > 0.0);

    let column = &children[1];
    assert_eq!(column["kind"], "column");
    let buttons = column["children"].as_array().expect("column children");
    assert_eq!(buttons.len(), 2);
    assert_eq!(buttons[0]["kind"], "button");
    assert_eq!(buttons[0]["text"], "Scene 1");
    assert_eq!(buttons[0]["bounds"]["width"], 200.0);
    assert_eq!(buttons[0]["bounds"]["height"], 48.0);
    assert_eq!(buttons[1]["kind"], "button");
    assert_eq!(buttons[1]["text"], "Scene 2");
    assert!(
        buttons[1]["bounds"]["y"].as_f64().unwrap() > buttons[0]["bounds"]["y"].as_f64().unwrap()
    );
}

#[test]
fn render_supports_module_qualified_entry_and_stdout_tree_dump() {
    let dir = create_project();
    write(
        dir.path(),
        "src/ui.aside",
        r##"
pub fn gallery() {
    stage.replace(
        stack(width: 400, height: 240, background: "#223344") {
            text("Module Gallery", x: 16, y: 16, font_size: 24, color: "#ffffff");
        }
    );
}
"##,
    );

    let output = command(
        dir.path(),
        &[
            "render",
            "--entry",
            "ui::gallery",
            "--size",
            "400x240",
            "--settle-frames",
            "3",
            "--dump-tree",
            "-",
        ],
    );
    let tree = success(output);
    assert_eq!(tree["viewport"]["width"], 400);
    assert_eq!(tree["viewport"]["height"], 240);
    assert_eq!(tree["root"]["kind"], "stack");
    assert_eq!(tree["root"]["children"][0]["text"], "Module Gallery");
}

#[test]
fn render_json_summary_reports_metadata() {
    let dir = create_project();
    let tree_path = dir.path().join("out/tree.json");
    let report = success(command(
        dir.path(),
        &[
            "render",
            "--size",
            "800x450",
            "--dump-tree",
            tree_path.to_str().unwrap(),
            "--format",
            "json",
        ],
    ));
    assert_eq!(report["status"], "rendered");
    assert_eq!(report["entry"], "main::main");
    assert_eq!(report["size"]["width"], 800);
    assert_eq!(report["size"]["height"], 450);
    assert!(tree_path.is_file());
}

#[test]
fn render_errors_on_missing_entry_invalid_size_missing_outputs_and_runtime_fault() {
    let dir = create_project();

    // Missing entry function
    let missing_entry = json_report(
        command(
            dir.path(),
            &[
                "render",
                "--entry",
                "does_not_exist",
                "--dump-tree",
                "-",
                "--format",
                "json",
            ],
        ),
        1,
    );
    assert_eq!(missing_entry["status"], "error");
    assert_eq!(missing_entry["stage"], "entry");

    // Invalid size (zero width)
    let bad_size = command(
        dir.path(),
        &["render", "--size", "0x360", "--dump-tree", "-"],
    );
    assert_ne!(bad_size.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&bad_size.stderr);
    assert!(stderr.contains("greater than 0"), "{stderr}");

    // Invalid size (malformed)
    let bad_size_fmt = command(
        dir.path(),
        &["render", "--size", "not-a-size", "--dump-tree", "-"],
    );
    assert_ne!(bad_size_fmt.status.code(), Some(0));

    // Neither --screenshot nor --dump-tree provided
    let no_output = json_report(
        command(dir.path(), &["render", "--headless", "--format", "json"]),
        2,
    );
    assert_eq!(no_output["status"], "error");
    assert_eq!(no_output["stage"], "usage");

    // Runtime fault in entry function
    let fault = json_report(
        command(
            dir.path(),
            &[
                "render",
                "--entry",
                "faulty_page",
                "--dump-tree",
                "-",
                "--format",
                "json",
            ],
        ),
        1,
    );
    assert_eq!(fault["status"], "error");
    assert_eq!(fault["stage"], "runtime");
}

#[test]
fn render_preflights_both_outputs_before_replacing_any_file() {
    let dir = create_project();
    let input = dir.path().join("src/main.aside");
    let source = fs::read(&input).unwrap();
    let png = dir.path().join("preview.png");
    fs::write(&png, b"old").unwrap();
    for tree in [
        "src/main.aside",
        "resources/art.png",
        "reel.toml",
        "./preview.png",
        "other/../preview.png",
    ] {
        let out = command(
            dir.path(),
            &["render", "--screenshot", "preview.png", "--dump-tree", tree],
        );
        assert_eq!(out.status.code(), Some(2), "{tree}");
        assert_eq!(fs::read(&png).unwrap(), b"old");
        assert_eq!(fs::read(&input).unwrap(), source);
    }
}

#[test]
fn render_keeps_image_pixels_for_repeated_draws() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("resources")).unwrap();
    for name in ["green.jpg", "green.webp"] {
        image::RgbImage::from_pixel(8, 8, image::Rgb([0x22, 0xcc, 0x33]))
            .save(dir.path().join("resources").join(name))
            .unwrap();
    }
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0xe8, 0x41, 0x35, 0xff]))
        .save(dir.path().join("resources/marker.png"))
        .unwrap();
    write(
        dir.path(),
        "src/main.aside",
        r#"fn main() {
            stage.replace(stack(width: 64, height: 32) {
                image("marker.png", x: 4, y: 4, width: 8, height: 8);
                image("marker.png", x: 32, y: 12, width: 8, height: 8);
                image("green.jpg", x: 4, y: 20, width: 8, height: 8);
                image("green.webp", x: 48, y: 12, width: 8, height: 8);
            });
        }"#,
    );
    let output = command(
        dir.path(),
        &["render", "--size", "64x32", "--screenshot", "image.png"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pixels = image::open(dir.path().join("image.png"))
        .unwrap()
        .to_rgba8();
    for (x, y) in [(8, 8), (36, 16)] {
        assert_eq!(pixels.get_pixel(x, y).0, [0xe8, 0x41, 0x35, 0xff]);
    }
    for (x, y) in [(8, 24), (52, 16)] {
        let [r, g, b, a] = pixels.get_pixel(x, y).0;
        assert!(r < 48 && g > 190 && b < 66 && a == 255, "{x}, {y}");
    }
    assert_ne!(pixels.get_pixel(20, 10), pixels.get_pixel(8, 8));
}

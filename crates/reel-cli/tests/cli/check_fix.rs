use crate::support::cli::{command, json_report, success, write};
use std::fs;

#[test]
fn check_fix_applies_structured_fixes_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let source = r##"async fn helper() {
    let x = await 42;
    let img = image("bg.png", alpha_layout: "top-bottom");
    let lbl = text("hello", color: "#fff");
    return (x, img, lbl);
}
fn main() {
    let _ = helper();
}
"##;
    write(dir.path(), "src/main.aside", source);
    write(dir.path(), "resources/bg.png", "png");

    // First run with --fix should repair all 4 mistakes and verify cleanly.
    let output = command(dir.path(), &["check", "--fix", "--format", "json"]);
    let report = success(output);
    assert_eq!(report["status"], "verified", "{report:?}");
    assert!(
        report["fixed"].as_u64().unwrap_or(0) >= 4,
        "expected at least 4 fixes applied, got: {report:?}"
    );

    let updated = fs::read_to_string(dir.path().join("src/main.aside")).unwrap();
    assert!(!updated.contains("async fn"), "{updated}");
    assert!(!updated.contains("await 42"), "{updated}");
    assert!(updated.contains(r#""top_bottom""#), "{updated}");
    assert!(updated.contains(r##""#ffffff""##), "{updated}");

    // Second run with --fix should be a no-op (idempotent).
    let second = command(dir.path(), &["check", "--fix", "--format", "json"]);
    let report2 = success(second);
    assert_eq!(report2["status"], "verified", "{report2:?}");
    assert_eq!(report2["fixed"], 0, "{report2:?}");
}

#[test]
fn check_fix_human_output_reports_applied_fixes() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "src/main.aside",
        "async fn main() { let x = await 1; return x; }\n",
    );

    let output = command(dir.path(), &["check", "--fix"]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Fixed 2 issue(s):"), "{stdout}");
    assert!(stdout.contains("check passed"), "{stdout}");
}

#[test]
fn check_validates_explicit_resources_prefix_paths() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "resources/cg/present.png", "png");
    write(
        dir.path(),
        "src/main.aside",
        r#"fn main() {
    let pages = ["resources/cg/present.png", "resources/cg/missing.png"];
    return pages;
}
"#,
    );

    let output = command(dir.path(), &["check", "--format", "json"]);
    let report = json_report(output, 0);
    assert_eq!(report["status"], "verified", "{report:?}");
    let diagnostics = report["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(
        diagnostics[0]["message"]
            .as_str()
            .unwrap()
            .contains("resources/cg/missing.png"),
        "{diagnostics:?}"
    );
}

#[test]
fn check_fix_keeps_comments_between_async_and_fn() {
    let dir = tempfile::tempdir().unwrap();
    let input = "async /* 中文 */ fn main() {}\n";
    write(dir.path(), "src/main.aside", input);
    success(command(dir.path(), &["check", "--fix", "--format", "json"]));
    assert_eq!(
        fs::read_to_string(dir.path().join("src/main.aside")).unwrap(),
        "/* 中文 */ fn main() {}\n"
    );
}

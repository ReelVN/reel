//! Integration tests for `reel api-schema`.
use serde_json::Value;
use std::process::Command;

#[test]
fn api_schema_json_is_valid_deterministic_and_canonical() {
    let run = || {
        let output = Command::new(env!("CARGO_BIN_EXE_reel"))
            .args(["api-schema", "--format", "json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let first = run();
    let second = run();
    assert_eq!(first, second, "api-schema output must be deterministic");

    let parsed: Value = serde_json::from_str(&first).expect("valid JSON");
    assert_eq!(parsed["schema_version"], 1);
    assert!(parsed["modules"].as_array().is_some_and(|m| !m.is_empty()));
    assert!(parsed["types"].as_array().is_some_and(|t| !t.is_empty()));
    assert!(
        parsed["functions"]
            .as_array()
            .is_some_and(|f| !f.is_empty())
    );
    assert!(
        parsed["node_properties"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
    );

    let writing_mode = parsed["node_properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "writing_mode")
        .expect("writing_mode property");
    let choices: Vec<&str> = writing_mode["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(choices, vec!["horizontal_tb", "vertical_rl", "vertical_lr"]);

    let audio_stop = parsed["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["symbol"] == "reel::audio::stop")
        .expect("reel::audio::stop");
    let stop_params: Vec<&str> = audio_stop["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(stop_params.contains(&"fade_out"));
    assert!(!stop_params.contains(&"fade"));

    let props = parsed["node_properties"].as_array().unwrap();
    let find_prop = |name: &str| {
        props
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("missing node property {name}"))
    };

    let padding = find_prop("padding");
    let padding_ty = padding["type"].as_str().unwrap();
    assert!(
        padding_ty.contains("(int | float, int | float)"),
        "padding type: {padding_ty}"
    );
    assert!(
        padding_ty.contains("(int | float, int | float, int | float, int | float)"),
        "padding type: {padding_ty}"
    );
    assert_eq!(padding["animatable"], true);

    let background = find_prop("background");
    let bg_ty = background["type"].as_str().unwrap();
    assert!(bg_ty.contains("string"), "background type: {bg_ty}");
    assert!(
        bg_ty.contains("reel::types::LinearGradient"),
        "background type: {bg_ty}"
    );
    assert_eq!(background["animatable"], true);

    for color_prop in [
        "color",
        "background",
        "border_color",
        "text_outline_color",
        "text_shadow_color",
    ] {
        assert_eq!(
            find_prop(color_prop)["animatable"],
            true,
            "{color_prop} must be animatable"
        );
    }

    let box_shadow_prop = find_prop("box_shadow");
    assert!(
        box_shadow_prop["type"]
            .as_str()
            .unwrap()
            .contains("reel::types::BoxShadow")
    );

    let pointer_events = find_prop("pointer_events");
    let pe_choices: Vec<&str> = pointer_events["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(pe_choices, vec!["auto", "none"]);

    assert!(
        parsed["types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "reel::types::BoxShadow"),
        "reel::types::BoxShadow must be exported"
    );
    let box_shadow_fn = parsed["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["symbol"] == "reel::box_shadow")
        .expect("reel::box_shadow function");
    let bs_params: Vec<&str> = box_shadow_fn["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(bs_params, vec!["x", "y", "blur", "color", "spread"]);

    let linear_gradient_fn = parsed["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["symbol"] == "reel::linear_gradient")
        .expect("reel::linear_gradient function");
    let space_param = linear_gradient_fn["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "space")
        .expect("linear_gradient space param");
    let space_choices: Vec<&str> = space_param["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(space_choices, vec!["bounds", "glyph"]);
}

#[test]
fn api_schema_rejects_unsupported_format() {
    let output = Command::new(env!("CARGO_BIN_EXE_reel"))
        .args(["api-schema", "--format", "yaml"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

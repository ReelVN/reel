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
}

#[test]
fn api_schema_rejects_unsupported_format() {
    let output = Command::new(env!("CARGO_BIN_EXE_reel"))
        .args(["api-schema", "--format", "yaml"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

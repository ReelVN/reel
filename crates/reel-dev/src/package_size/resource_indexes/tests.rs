use super::*;
use reel_core::{
    identity::{AssetKey, AssetSource},
    io::AssetIo,
};
use reel_package::archive::ArchiveWriter;
use std::path::{Path, PathBuf};

fn archive(root: &Path, name: &str, rows: &[(&str, &[u8])], compress: bool) -> PathBuf {
    let path = root.join(name);
    let mut writer =
        ArchiveWriter::new(fs::File::create(&path).unwrap(), ArchiveKind::Resources).unwrap();
    for &(name, mut bytes) in rows {
        if compress {
            writer.add(name, &mut bytes).unwrap();
        } else {
            writer.add_raw(name, &mut bytes).unwrap();
        }
    }
    writer.finish().unwrap();
    path
}

#[test]
fn multiple_volumes_keep_one_index_charge_and_count_utf8_paths() {
    let root = tempfile::tempdir().unwrap();
    let first = archive(
        root.path(),
        "resources.rpk",
        &[("图/背景.png", b"old")],
        false,
    );
    let second = archive(
        root.path(),
        "resources-002.rpk",
        &[("图/背景.png", b"replacement"), ("语音/一.opus", b"voice")],
        false,
    );
    let paths = [first, second];
    let report = summarize(&paths, root.path(), METADATA_POLICY_BYTES).unwrap();
    let path_bytes = ("图/背景.png".len() * 2 + "语音/一.opus".len()) as u64;
    assert_eq!(
        report["entries"], 3,
        "overlaid entries still occupy both physical indexes"
    );
    assert_eq!(report["utf8_path_bytes"], path_bytes);
    assert_eq!(report["host_layout_crosscheck"], true);
    assert_eq!(report["vita32_projection"]["available"], true);
    assert_eq!(
        report["vita32_projection"]["retained_bytes"],
        40 + 2 * 24 + 2 * 48 + 3 * 72 + path_bytes
    );
    assert_eq!(
        report["host_native"]["metadata_tickets"], 3,
        "one mount ticket plus one ticket per archive"
    );

    let metadata = pool(BudgetCategory::Metadata, HOST_MEASUREMENT_BYTES);
    let temporary = pool(BudgetCategory::Temporary, SCRATCH_BYTES as u64);
    let io = PackIo::open(
        paths,
        None,
        "vita".into(),
        &temporary,
        &metadata,
        QueueLimits {
            max_requests: 32,
            max_bytes: 1 << 20,
        },
        WakeSignal::new(|| {}),
    )
    .unwrap();
    let before = metadata.usage();
    let info = io
        .indexed_info(&AssetSource {
            key: AssetKey("图/背景.png".into()),
            version: None,
        })
        .unwrap();
    assert_eq!(
        info.length,
        Some(11),
        "the actual mount preserves last-volume precedence"
    );
    assert_eq!(
        metadata.usage().bytes,
        before.bytes,
        "foreground index access must not construct a second charged copy"
    );
    assert_eq!(metadata.usage().tickets, before.tickets);
}

#[test]
fn compressed_indexes_charge_one_separate_range_workspace() {
    let root = tempfile::tempdir().unwrap();
    let repeated = vec![0; 32 * 1024];
    let first = archive(
        root.path(),
        "resources.rpk",
        &[("文字/一.txt", &repeated)],
        true,
    );
    let second = archive(
        root.path(),
        "resources-002.rpk",
        &[("文字/二.txt", &repeated)],
        true,
    );
    let report = summarize(&[first, second], root.path(), METADATA_POLICY_BYTES).unwrap();
    assert_eq!(report["host_layout_crosscheck"], true);
    assert_eq!(report["host_native"]["temporary_scratch_bytes"], 128 * 1024);
    assert_eq!(
        report["vita32_projection"]["temporary_scratch_bytes"],
        128 * 1024
    );
    let path_bytes = ("文字/一.txt".len() + "文字/二.txt".len()) as u64;
    assert_eq!(
        report["vita32_projection"]["retained_bytes"],
        40 + 2 * 24 + 2 * 48 + 2 * 72 + path_bytes + 168
    );
}

#[test]
fn parsing_peak_rejection_is_reported_without_claiming_a_complete_mount() {
    let root = tempfile::tempdir().unwrap();
    let path = archive(
        root.path(),
        "resources.rpk",
        &[("中文/背景.png", b"image")],
        false,
    );
    let accepted = measure_mount(
        std::slice::from_ref(&path),
        HOST_MEASUREMENT_BYTES,
        METADATA_POLICY_BYTES,
    );
    assert!(accepted.peak_bytes > accepted.retained_bytes.unwrap());
    let rejected = measure_mount(&[path], accepted.peak_bytes - 1, METADATA_POLICY_BYTES);
    assert!(!rejected.mounted);
    assert!(!rejected.peak_complete);
    assert!(rejected.retained_bytes.is_none());
    assert!(
        rejected
            .error
            .unwrap()
            .contains("archive index metadata requires")
    );
    assert_eq!(
        rejected.metadata_tickets, 0,
        "failure releases earlier mount reservations"
    );
}

#[test]
fn resource_root_must_be_a_directory_containing_the_input_asb() {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("game.asb");
    fs::write(&input, b"not decoded by the directory check").unwrap();
    assert!(data_root(&input, root.path()).is_ok());
    assert!(
        data_root(&input, &input)
            .unwrap_err()
            .to_string()
            .contains("data directory")
    );
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    assert!(
        data_root(&input, &other)
            .unwrap_err()
            .to_string()
            .contains("directly inside")
    );
    assert!(data_root(&input, &root.path().join("absent")).is_err());
}

#[test]
fn malformed_later_archive_is_rejected_by_the_production_parser() {
    let root = tempfile::tempdir().unwrap();
    let valid = archive(root.path(), "resources.rpk", &[("known", b"bytes")], false);
    let invalid = root.path().join("resources-002.rpk");
    fs::write(&invalid, b"not a Reel archive").unwrap();
    let error = summarize(&[valid, invalid], root.path(), METADATA_POLICY_BYTES).unwrap_err();
    assert!(error.to_string().contains("resources-002.rpk"));
}

#[test]
#[cfg(target_pointer_width = "64")]
fn a_larger_host_record_does_not_hide_a_passing_vita_projection() {
    let root = tempfile::tempdir().unwrap();
    let path = archive(root.path(), "resources.rpk", &[("a", b"")], false);
    // A scaled policy makes the actual 80-byte host record reject while the
    // calibrated 72-byte ARM record fits, without a 32-MiB synthetic fixture.
    let report = summarize(&[path], root.path(), 300).unwrap();
    assert_eq!(report["host_native"]["mounted"], true);
    assert_eq!(report["host_native"]["within_metadata_policy"], false);
    assert_eq!(report["vita32_projection"]["available"], true);
    assert_eq!(report["vita32_projection"]["within_metadata_policy"], true);
    assert_eq!(report["host_native"]["peak_bytes"], 322);
    assert_eq!(report["vita32_projection"]["peak_bytes"], 258);
}

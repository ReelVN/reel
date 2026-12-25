use super::*;

#[cfg(feature = "performance")]
mod lifecycle;

#[test]
fn recording_keeps_bounded_history_and_writes_complete_totals() {
    let mut recording = Recording::new();
    // Exercise the sampling entry point before filling the history with timed rows.
    recording.record(Instant::now(), None, 4096, "First");
    let draw = reel_core::profile::Phase::Draw as usize;
    let initial_calls = recording.total.phases.calls[draw];
    for index in 2..=600 {
        let mut row = Row {
            elapsed: index * 300_000,
            active: 60_000,
            max_loop: 60_000,
            loops: 1,
            ..Default::default()
        };
        row.phases.calls[draw] = 1;
        recording.record_row(if index <= 300 { "First" } else { "Second" }, row, None);
    }
    assert_eq!(recording.windows.len(), WINDOWS);
    assert_eq!(recording.slow.len(), SLOW);
    assert_eq!(recording.total.loops, 600);
    assert_eq!(recording.segments[0].1.loops, 300);
    assert_eq!(recording.segment.1.loops, 300);
    recording.record_device([77; device::NAMES.len()], 512, 256);
    assert_eq!(recording.total.gpu, 4096);
    assert_eq!(recording.total.phases.calls[draw], initial_calls + 599);
    let mut output = Vec::new();
    recording
        .report(&mut output, "Window\tlight", "Device failure")
        .unwrap();
    let text = String::from_utf8(output).unwrap();
    let rows: Vec<_> = text.lines().skip(5).collect();
    let width = rows[0].split('\t').count();
    assert!(
        rows[1..]
            .iter()
            .all(|line| line.split('\t').count() == width)
    );
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("window\t"))
            .count(),
        WINDOWS
    );
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("slow\t"))
            .count(),
        SLOW
    );
    let mut output = Vec::new();
    recording.device.write(&mut output).unwrap();
    let device_text = String::from_utf8(output).unwrap();
    let rows: Vec<_> = device_text.lines().skip(1).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].split('\t').count(), device::NAMES.len() + 1);
    assert_eq!(rows[1].split('\t').count(), device::NAMES.len() + 1);
    assert!(rows[1].ends_with("\t77"));
}

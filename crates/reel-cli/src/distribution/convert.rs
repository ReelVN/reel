//! Ordered conversion with one bounded request and result per active worker.
use crate::resource_conversion::MEMORY_BYTES;
use std::{
    collections::VecDeque,
    io,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
};

type Task<'a, T> = Box<dyn FnOnce() -> io::Result<T> + Send + 'a>;

pub(super) enum Job<'a, T> {
    /// Reuse, direct copy or a video that owns all cores.
    Direct(T),
    Convert(u64, Task<'a, T>),
}

struct Worker<'a, T> {
    input: SyncSender<Task<'a, T>>,
    output: Receiver<io::Result<T>>,
}

pub(super) fn ordered<'a, T: Send + 'a>(
    jobs: impl Iterator<Item = io::Result<Job<'a, T>>>,
    mut write: impl FnMut(T) -> io::Result<()>,
) -> io::Result<()> {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    thread::scope(|scope| {
        let mut idle = Vec::new();
        let mut pending = VecDeque::<(u64, Worker<'a, T>)>::new();
        let mut available = MEMORY_BYTES;
        let mut jobs = jobs.peekable();
        loop {
            let can_start = matches!(jobs.peek(), Some(Ok(Job::Convert(n, _)))
                if *n <= available && pending.len() < cores);
            if !can_start && let Some((bytes, worker)) = pending.pop_front() {
                // Keep the reservation until the ordered writer releases the result.
                write(worker.output.recv().map_err(io::Error::other)??)?;
                available += bytes;
                idle.push(worker);
                continue;
            }
            let (bytes, convert) = match jobs.next().transpose()? {
                None => break,
                Some(Job::Direct(value)) => {
                    write(value)?;
                    continue;
                }
                Some(Job::Convert(bytes, run)) => (bytes, run),
            };
            let worker = if let Some(worker) = idle.pop() {
                worker
            } else {
                let (input, work) = sync_channel::<Task<'a, T>>(1);
                let (done, output) = sync_channel(1);
                thread::Builder::new().spawn_scoped(scope, move || {
                    while let Ok(run) = work.recv() {
                        if done.send(run()).is_err() {
                            break;
                        }
                    }
                })?;
                Worker { input, output }
            };
            worker
                .input
                .send(convert)
                .map_err(|_| io::Error::other("conversion worker stopped"))?;
            pending.push_back((bytes, worker));
            available -= bytes;
        }
        Ok(())
    })
}

#[test]
fn converted_entries_preserve_bytes_and_exact_volume_limits() {
    use super::{Distribution, ResourceTarget, Volumes, resource_conversion};
    use std::{cell::Cell, fs};

    let root = tempfile::tempdir().unwrap();
    let png = root.path().join("input.png");
    image::RgbaImage::from_pixel(64, 32, image::Rgba([32, 48, 0, 255]))
        .save(&png)
        .unwrap();
    let target = ResourceTarget::parse("vita").unwrap();
    let pack = |dir: &str, old: &str, count: usize, cap| -> io::Result<_> {
        let output = root.path().join(dir);
        fs::create_dir(&output)?;
        let files = resource_conversion::select(
            root.path(),
            &target,
            (0..count)
                .rev()
                .map(|i| (format!("{i:02}.png"), png.clone()))
                .collect(),
        )?;
        let volumes = Volumes {
            previous: &root.path().join(old),
            staging: &output,
            target: &target,
            cap,
        };
        let mut manifest = Distribution {
            game_id: "images".into(),
            volumes: vec![],
            text: None,
            resources: vec![],
            loose: None,
            vita_script_memory_mib: None,
        };
        let seen = Cell::new(0);
        let (_, hits) = volumes.pack(&mut manifest, &files, &mut None, &|done, total| {
            assert_eq!((done, total), (seen.get() + 1, count));
            seen.set(done);
        })?;
        assert_eq!(seen.get(), count);
        let bytes = manifest
            .resources
            .iter()
            .map(|name| fs::read(output.join(name)))
            .collect::<io::Result<Vec<_>>>()?;
        Ok((bytes, hits))
    };
    let cap = pack("one", "missing", 1, u64::MAX).unwrap().0[0].len() as u64;
    let (cold, hits) = pack("cold", "missing", 8, cap).unwrap();
    assert_eq!((cold.len(), hits), (8, 0));
    let (again, _) = pack("again", "missing", 8, cap).unwrap();
    assert_eq!(cold, again);
    let (warm, hits) = pack("warm", "cold", 8, cap).unwrap();
    assert_eq!(hits, 8);
    assert_eq!(warm, cold);
    // Changing the limit, removing a suffix and appending again must use the
    // same boundaries and fingerprints as a fresh export.
    let merged = pack("merged", "cold", 8, u64::MAX).unwrap();
    assert_eq!(merged.1, 8);
    assert_eq!(merged.0, pack("all", "missing", 8, u64::MAX).unwrap().0);
    let shortened = pack("short", "merged", 5, u64::MAX).unwrap();
    assert_eq!(shortened.1, 5);
    assert_eq!(shortened.0, pack("five", "missing", 5, u64::MAX).unwrap().0);
    assert_eq!(pack("append", "short", 8, u64::MAX).unwrap(), (merged.0, 5));
    for (dir, old) in [("fresh-small", "missing"), ("reused-small", "cold")] {
        let error = pack(dir, old, 8, cap - 1).unwrap_err();
        assert_eq!(
            error.to_string(),
            "00.png exceeds the platform volume limit"
        );
    }
    fs::write(
        root.path().join("resources.toml"),
        "[[targets.vita]]\nmatch = '04.png'\nconvert = 'webp'\nquality = 90\n",
    )
    .unwrap();
    let edited = pack("edited", "merged", 8, u64::MAX).unwrap();
    assert_eq!(edited.1, 7);
    assert_eq!(edited.0, pack("lossy", "missing", 8, u64::MAX).unwrap().0);
}

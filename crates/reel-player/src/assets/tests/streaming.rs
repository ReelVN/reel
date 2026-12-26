use super::*;
use std::{
    io::Read,
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
#[cfg(not(target_os = "vita"))]
fn preview_conversion_yields_the_file_service_to_stream_refills() {
    use std::sync::atomic::AtomicBool;
    struct Slow(mpsc::Sender<bool>);
    impl PrepareFile for Slow {
        fn pending(&self, name: &str) -> bool {
            name == "movie"
        }
        fn resolve(
            &self,
            name: &str,
            cancelled: &AtomicBool,
        ) -> std::io::Result<Option<&std::path::Path>> {
            if !self.pending(name) {
                return Ok(None);
            }
            self.0.send(false).unwrap();
            while !cancelled.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.0.send(true).unwrap();
            Err(std::io::ErrorKind::Interrupted.into())
        }
    }
    let (send, signal) = mpsc::channel();
    let assets = Assets::directory_with_prepared(
        AssetOptions::default(),
        fixture_directory(),
        SelectedFiles {
            prepare: Some(Arc::new(Slow(send))),
            ..Default::default()
        },
    );
    let (_control, mut playing) = assets.stream("assets/panels.png").unwrap();
    playing.open().unwrap();
    let (cancel, mut movie) = assets.stream("movie").unwrap();
    let worker = std::thread::spawn(move || movie.open());
    let timeout = Duration::from_secs(5);
    assert!(!signal.recv_timeout(timeout).unwrap());
    let (send, bytes) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut data = Vec::new();
        playing.read_to_end(&mut data).unwrap();
        send.send(data).unwrap();
    });
    let read = bytes.recv_timeout(timeout);
    cancel.cancel();
    assert!(signal.recv_timeout(timeout).unwrap());
    assert_eq!(read.unwrap(), *PANELS);
    assert!(worker.join().unwrap().is_err());
    reader.join().unwrap();
    assets.close();
}

#[test]
fn decoder_reads_do_not_wake_an_idle_primary_io_consumer() {
    let assets = Assets::directory(
        AssetOptions {
            input_bytes: 16,
            ..Default::default()
        },
        crate::assets::tests::fixture_directory(),
    );
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    assets.set_waker(Arc::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    let (control, mut reader) = assets.stream("assets/panels.png").unwrap();
    let (send, receive) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        send.send((reader, bytes))
            .unwrap_or_else(|_| panic!("reader receiver closed"));
    });
    let (reader, bytes) = receive.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(bytes, *PANELS);
    assert!(control.version().is_some());
    assert_eq!(
        wakes.load(Ordering::Relaxed),
        0,
        "reader completions belong to the decoder"
    );
    assert!(!assets.needs_poll());
    drop(reader);
    drop(control);
    worker.join().unwrap();
    assets.close();
}

#[test]
fn cancel_and_close_release_in_flight_readers_without_a_host_pump() {
    for close in [false, true] {
        let limits = QueueLimits {
            max_requests: 4,
            max_bytes: 1 << 20,
        };
        let mut control = None;
        let assets = with_reader(AssetOptions::default(), |wake| {
            let io = MemoryReader::new(
                MemoryAssetIo::new(limits, wake.clone()),
                wake.clone(),
                false,
            );
            control = Some(io.control());
            Box::new(io)
        });
        let io = control.unwrap();
        let (control, mut reader) = assets.stream("pending").unwrap();
        let (send, receive) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            send.send(reader.open()).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while io.lock().unwrap().read_usage().pending == 0 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        if close {
            assets.close();
        } else {
            control.cancel();
        }
        assert_eq!(
            receive
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::BrokenPipe
        );
        worker.join().unwrap();
        assert_eq!(io.lock().unwrap().read_usage().requests, 0);
        assert_eq!(assets.0.borrow().storage.stream_input.usage().bytes, 0);
        assets.close();
    }
}

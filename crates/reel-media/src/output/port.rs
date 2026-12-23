//! One native output port, retained across output/session ownership transfers.
use crate::{AudioError, AudioErrorKind};
use std::sync::Mutex;

pub(crate) trait RetiringStream: Send {
    fn begin_stop(&self) -> Result<(), AudioError>;
    fn poll_stop(&mut self) -> Result<bool, AudioError>;
}
enum Slot<S> {
    Available,
    Active(u64),
    Closing {
        id: u64,
        stream: S,
        release: Release,
    },
}
enum Release {
    Requested,
    RequestFailed,
    Retrying,
    Failed(AudioError),
}
struct Inner<S> {
    slot: Slot<S>,
    next: u64,
    completed: u64,
}
pub(crate) struct NativePort<S>(Mutex<Inner<S>>);
impl<S: RetiringStream> NativePort<S> {
    pub fn new() -> Self {
        Self(Mutex::new(Inner {
            slot: Slot::Available,
            next: 1,
            completed: 0,
        }))
    }
    fn poll(inner: &mut Inner<S>) -> Result<(), AudioError> {
        let Slot::Closing {
            id,
            stream,
            release,
        } = &mut inner.slot
        else {
            return Ok(());
        };
        if let Release::Failed(error) = release {
            return Err(error.clone());
        }
        // Vita keeps the port and both PCM blocks on release failure. Its
        // worker waits for a new request. Ordinary pending drain needs none.
        let result = match stream.poll_stop() {
            Ok(true) => {
                inner.completed = *id;
                inner.slot = Slot::Available;
                return Ok(());
            }
            Ok(false) if !matches!(release, Release::RequestFailed) => return Ok(()),
            Err(error) if matches!(release, Release::Retrying) => Err(error),
            _ => {
                *release = Release::Retrying;
                stream.begin_stop()
            }
        };
        if let Err(error) = &result {
            *release = Release::Failed(error.clone());
        }
        result
    }
    pub fn reserve(&self) -> Result<u64, AudioError> {
        let mut inner = self.0.lock().expect("native port poisoned");
        Self::poll(&mut inner)?;
        if !matches!(inner.slot, Slot::Available) {
            return Err(AudioError::new(
                AudioErrorKind::Busy,
                "previous native audio port has not closed",
            ));
        }
        let next = inner.next.checked_add(1).ok_or_else(|| {
            AudioError::new(
                AudioErrorKind::Unavailable,
                "native audio port generation exhausted",
            )
        })?;
        let id = inner.next;
        inner.next = next;
        inner.slot = Slot::Active(id);
        Ok(id)
    }
    pub fn reject_open(&self, id: u64) {
        let mut inner = self.0.lock().expect("native port poisoned");
        assert!(matches!(inner.slot, Slot::Active(active) if active == id));
        inner.completed = id;
        inner.slot = Slot::Available;
    }
    pub fn retire(&self, id: u64, stream: S) -> Result<(), AudioError> {
        let mut inner = self.0.lock().expect("native port poisoned");
        assert!(matches!(inner.slot, Slot::Active(active) if active == id));
        let result = stream.begin_stop();
        let release = if result.is_ok() {
            Release::Requested
        } else {
            Release::RequestFailed
        };
        inner.slot = Slot::Closing {
            id,
            stream,
            release,
        };
        result
    }
    pub fn poll_close(&self, id: u64) -> Result<bool, AudioError> {
        let mut inner = self.0.lock().expect("native port poisoned");
        if matches!(&inner.slot, Slot::Closing { id: closing, .. } if *closing == id) {
            Self::poll(&mut inner)?;
        }
        Ok(inner.completed >= id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    struct Stream {
        ready: Arc<AtomicBool>,
        failure: Arc<AtomicBool>,
        requests: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }
    impl RetiringStream for Stream {
        fn begin_stop(&self) -> Result<(), AudioError> {
            self.requests.fetch_add(1, Ordering::Relaxed);
            self.failure.store(false, Ordering::Release);
            Ok(())
        }
        fn poll_stop(&mut self) -> Result<bool, AudioError> {
            if self.failure.load(Ordering::Acquire) {
                Err(AudioError::new(
                    AudioErrorKind::DeviceFailure,
                    "release rejected",
                ))
            } else {
                Ok(self.ready.load(Ordering::Acquire))
            }
        }
    }
    impl Drop for Stream {
        fn drop(&mut self) {
            assert!(self.ready.load(Ordering::Acquire));
            self.drops.fetch_add(1, Ordering::Release);
        }
    }
    #[test]
    fn pending_and_failed_close_retain_one_real_owner_and_generation_receipt_survives_replacement()
    {
        let ready = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let stream = || Stream {
            ready: ready.clone(),
            failure: failure.clone(),
            requests: requests.clone(),
            drops: drops.clone(),
        };
        let port = NativePort::new();
        let first = port.reserve().unwrap();
        assert_eq!(port.reserve().unwrap_err().kind, AudioErrorKind::Busy);
        port.retire(first, stream()).unwrap();
        assert!(!port.poll_close(first).unwrap());
        assert_eq!(port.reserve().unwrap_err().kind, AudioErrorKind::Busy);
        assert_eq!(drops.load(Ordering::Acquire), 0);
        assert_eq!(requests.load(Ordering::Relaxed), 1);
        failure.store(true, Ordering::Release);
        assert!(!port.poll_close(first).unwrap());
        assert_eq!(port.reserve().unwrap_err().kind, AudioErrorKind::Busy);
        assert_eq!(requests.load(Ordering::Relaxed), 2);
        assert_eq!(drops.load(Ordering::Acquire), 0);
        ready.store(true, Ordering::Release);
        assert!(port.poll_close(first).unwrap());
        assert_eq!(drops.load(Ordering::Acquire), 1);
        let second = port.reserve().unwrap();
        assert_ne!(first, second);
        assert!(
            port.poll_close(first).unwrap(),
            "older output receipt is independent of newer active port"
        );
        assert!(!port.poll_close(second).unwrap());
        port.reject_open(second);
        assert!(port.poll_close(second).unwrap());

        ready.store(false, Ordering::Release);
        let third = port.reserve().unwrap();
        port.retire(third, stream()).unwrap();
        failure.store(true, Ordering::Release);
        assert!(port.poll_close(first).unwrap());
        assert_eq!(requests.load(Ordering::Relaxed), 3);
        assert!(!port.poll_close(third).unwrap());
        failure.store(true, Ordering::Release);
        let error = port.poll_close(third).unwrap_err();
        assert_eq!(error.kind, AudioErrorKind::DeviceFailure);
        assert_eq!(port.reserve().unwrap_err(), error);
        assert_eq!(port.poll_close(third).unwrap_err(), error);
        assert!(port.poll_close(first).unwrap());
        assert_eq!(requests.load(Ordering::Relaxed), 4);
        assert_eq!(drops.load(Ordering::Acquire), 1);
        // Allow the fake driver to release its storage at test teardown.
        ready.store(true, Ordering::Release);
    }
}

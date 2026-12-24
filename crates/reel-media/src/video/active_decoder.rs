//! Platform-local guard ensuring only one Vita hardware video decoder is open.
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
pub(super) struct ActiveDecoderSlot(AtomicBool);

impl ActiveDecoderSlot {
    pub(super) const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    pub(super) fn acquire(&'static self) -> Result<ActiveDecoderGuard, String> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ActiveDecoderGuard { slot: self })
            .map_err(|_| {
                "Vita AvPlayer supports only one active hardware video decoder at a time".into()
            })
    }
}

/// Releases its slot when dropped. Place last in the decoder struct so native
/// player and frame pool resources drop before the slot becomes available.
#[derive(Debug)]
pub(super) struct ActiveDecoderGuard {
    slot: &'static ActiveDecoderSlot,
}

impl Drop for ActiveDecoderGuard {
    fn drop(&mut self) {
        self.slot.0.store(false, Ordering::Release);
    }
}

#[cfg(all(feature = "vita", target_os = "vita"))]
static VITA_ACTIVE_DECODER: ActiveDecoderSlot = ActiveDecoderSlot::new();

#[cfg(all(feature = "vita", target_os = "vita"))]
pub(super) fn acquire_vita_decoder() -> Result<ActiveDecoderGuard, String> {
    VITA_ACTIVE_DECODER.acquire()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_second_concurrent_decoder_until_first_drops() {
        static SLOT: ActiveDecoderSlot = ActiveDecoderSlot::new();
        let first = SLOT.acquire().expect("first decoder acquires slot");
        let err = SLOT
            .acquire()
            .expect_err("second concurrent decoder must be rejected");
        assert!(err.contains("one active hardware video decoder"));
        drop(first);
        let second = SLOT.acquire().expect("slot is released after drop");
        drop(second);
    }

    #[test]
    fn releases_slot_after_inner_fields_drop() {
        static SLOT: ActiveDecoderSlot = ActiveDecoderSlot::new();
        struct Observer {
            slot: &'static ActiveDecoderSlot,
            saw_occupied_on_drop: &'static AtomicBool,
        }
        impl Drop for Observer {
            fn drop(&mut self) {
                self.saw_occupied_on_drop
                    .store(self.slot.0.load(Ordering::Acquire), Ordering::Release);
            }
        }
        struct DecoderLike {
            _inner: Observer,
            _active_decoder: ActiveDecoderGuard,
        }
        static SAW_OCCUPIED: AtomicBool = AtomicBool::new(false);
        let decoder = DecoderLike {
            _inner: Observer {
                slot: &SLOT,
                saw_occupied_on_drop: &SAW_OCCUPIED,
            },
            _active_decoder: SLOT.acquire().expect("acquire slot"),
        };
        drop(decoder);
        assert!(SAW_OCCUPIED.load(Ordering::Acquire));
        assert!(!SLOT.0.load(Ordering::Acquire));
    }
}

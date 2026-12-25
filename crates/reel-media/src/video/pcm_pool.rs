//! One worker-owned PCM block; the publication ring owns independent samples.
use super::AudioFrames;
use reel_core::budget::{BudgetPool, Domain};

const FRAMES: usize = 1024;
const BYTES: u64 = (FRAMES * std::mem::size_of::<[f32; 2]>()) as u64;

#[derive(Default)]
pub(super) struct PcmPool(Option<AudioFrames>);
impl PcmPool {
    pub fn prepare(&mut self, budget: &BudgetPool) -> Result<&mut Vec<[f32; 2]>, String> {
        if self.0.is_none() {
            budget
                .try_reserve(Domain::Media, BYTES)
                .map_err(|e| super::budget_failure(budget, "PCM pool", BYTES, e).message)?;
            self.0 = Some(AudioFrames {
                pts: 0.,
                sample_rate: 0,
                frames: Vec::with_capacity(FRAMES),
                pool: budget.clone(),
            });
        }
        let packet = self.0.as_mut().unwrap();
        packet.frames.clear();
        Ok(&mut packet.frames)
    }
    pub fn publish(&mut self, pts: f64, sample_rate: u32) -> AudioFrames {
        let mut packet = self.0.take().expect("prepared PCM");
        packet.pts = pts;
        packet.sample_rate = sample_rate;
        packet
    }
    pub fn recycle(&mut self, packet: AudioFrames) {
        self.0 = Some(packet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_publication_reuses_one_block_and_keeps_idle_capacity_charged() {
        let budget = BudgetPool::new(BYTES);
        let mut pool = PcmPool::default();
        let mut pointer = None;
        for _ in 0..10_000 {
            let frames = pool.prepare(&budget).unwrap();
            assert_eq!(*pointer.get_or_insert(frames.as_ptr()), frames.as_ptr());
            frames.extend_from_slice(&[[0.25, -0.25]; FRAMES]);
            let packet = pool.publish(0., 48000);
            assert_eq!(budget.usage().bytes, BYTES);
            assert_eq!(packet.samples()[FRAMES - 1], [0.25, -0.25]);
            pool.recycle(packet);
            assert_eq!(budget.usage().bytes, BYTES);
        }
        assert_eq!(budget.usage().peak_bytes, BYTES);
        drop(pool);
        assert_eq!(budget.usage().bytes, 0);
    }
}

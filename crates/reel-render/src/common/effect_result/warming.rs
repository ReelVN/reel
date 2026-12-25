//! Reserve optional cache replacements before replay after stable observations.
use super::*;

impl Candidate {
    /// Publish a missing replacement only after the same dependencies were
    /// observed in submitted work. Abandoned candidates cannot request storage.
    pub(crate) fn observe_for_target<T>(self, size: [u32; 2]) -> Pending<T> {
        Pending {
            warming: self.observed.then_some(size),
            key: self.key,
            token: self.token,
            output: None,
            replaces_source: false,
            eligible: self.retain,
            tail_only: false,
        }
    }
}

impl<T> Cache<T> {
    /// Copy recent requests before any backend allocation or reclamation, so
    /// resource preparation never executes while the cache mutex is held.
    pub(crate) fn warming_targets(&self) -> Vec<[u32; 2]> {
        let state = self.0.lock().unwrap();
        state
            .entries
            .iter()
            .filter(|entry| {
                entry.output.is_none() && state.submitted.saturating_sub(entry.last_used) <= 1
            })
            .filter_map(|entry| entry.warming)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{effect, grid, probe};
    use super::*;

    #[test]
    fn cold_cache_requests_a_replacement_only_after_submitted_stability() {
        let cache = Cache::<u32>::default();
        let mut effect = effect();
        let scene = Arc::new(Scene::new());
        let make =
            |effect: &FrameEffect| cache.prepare(probe(effect, grid(), scene.clone())).unwrap();
        cache.publish(make(&effect).observe_for_target([32, 32]));
        assert!(cache.warming_targets().is_empty());
        drop(make(&effect).observe_for_target::<u32>([32, 32]));
        assert!(
            cache.warming_targets().is_empty(),
            "cancelled candidates are private"
        );
        cache.publish(make(&effect).observe_for_target([32, 32]));
        assert_eq!(cache.warming_targets(), [[32, 32]]);
        effect.values[0] = EffectValue::Float(1f32.to_bits());
        cache.publish(make(&effect).observe_for_target([32, 32]));
        assert!(
            cache.warming_targets().is_empty(),
            "changed inputs restart observation"
        );
        cache.publish(make(&effect).observe_for_target([32, 32]));
        assert!(!cache.warming_targets().is_empty());
        cache.publish(make(&effect).finish(7));
        assert!(
            cache.warming_targets().is_empty(),
            "retained pixels already own storage"
        );
        assert_eq!(cache.lookup(&probe(&effect, grid(), scene)).unwrap().1, 7);
    }

    #[test]
    fn warming_preserves_multiplicity_and_expires_after_inactive_submissions() {
        let cache = Cache::<u32>::default();
        let effect = effect();
        let scene = Arc::new(Scene::new());
        for _ in 0..2 {
            for owner in [1, 2] {
                let mut probe = probe(&effect, grid(), scene.clone());
                let Source::Recording(recording) = &mut probe.source else {
                    unreachable!()
                };
                recording.owner = owner;
                let candidate = cache.prepare(probe).unwrap();
                cache.publish(candidate.observe_for_target([32, 32]));
            }
        }
        assert_eq!(cache.warming_targets(), [[32, 32]; 2]);
        cache.submitted();
        assert!(!cache.warming_targets().is_empty());
        cache.submitted();
        assert!(cache.warming_targets().is_empty());
    }

    #[test]
    fn retained_consumer_retires_only_its_prefix_warming_request() {
        let cache = Cache::<u32>::default();
        let effect = effect();
        let scene = Arc::new(Scene::new());
        let mut unrelated = effect.clone();
        unrelated.definition = [52; 32];
        for _ in 0..2 {
            let first = cache
                .prepare(probe(&effect, grid(), scene.clone()))
                .unwrap();
            cache.publish(first.observe_for_target([32, 32]));
            let other = cache
                .prepare(probe(&unrelated, grid(), scene.clone()))
                .unwrap();
            cache.publish(other.observe_for_target([64, 32]));
        }
        let token = cache
            .lookup_content(&probe(&effect, grid(), scene.clone()))
            .unwrap();
        let downstream = || Probe::from_output(token, &effect, grid());
        let cancelled = cache
            .prepare(downstream())
            .unwrap()
            .finish_replacing_source(23);
        drop(cancelled);
        assert!(cache.warming_targets().contains(&[32, 32]));
        let observed = cache.prepare(downstream()).unwrap();
        cache.publish(observed.observe());
        assert!(cache.warming_targets().contains(&[32, 32]));
        let retained = cache.prepare(downstream()).unwrap();
        cache.publish(retained.finish_replacing_source(23));
        assert_eq!(
            cache.lookup_content(&probe(&effect, grid(), scene)),
            Some(token)
        );
        assert_eq!(cache.warming_targets(), [[64, 32]]);
        assert_eq!(cache.lookup(&downstream()).unwrap().1, 23);
    }

    #[test]
    fn sealed_pixels_fulfill_warming_even_when_not_selected_next_frame() {
        let cache = Cache::<u32>::default();
        let effect = effect();
        let scene = Arc::new(Scene::new());
        let make = || {
            cache
                .prepare(probe(&effect, grid(), scene.clone()))
                .unwrap()
        };
        cache.publish(make().observe_for_target([32, 32]));
        cache.publish(make().observe_for_target([32, 32]));
        assert!(!cache.warming_targets().is_empty());
        let mut pending = make().observe_for_target([32, 32]);
        pending.materialize(7, false);
        let token = pending.token;
        cache.publish(pending);
        assert_eq!(cache.release_tail_outputs(|_| false), 1);
        assert!(cache.warming_targets().is_empty());
        assert_eq!(
            cache.lookup_content(&probe(&effect, grid(), scene)),
            Some(token)
        );
    }
}

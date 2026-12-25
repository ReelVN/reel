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
}

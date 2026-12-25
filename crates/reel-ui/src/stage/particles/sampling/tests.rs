use super::*;
use crate::stage::particles::ParticleEmission;
fn emission(sequence: u64, burst: u64, rate: f64) -> ParticleEmission {
    ParticleEmission {
        sequence,
        started: 0.,
        paused: false,
        frame: ParticleFrame {
            origin: [-20., 15.],
            extent: [960., 544.],
            elapsed: 0.,
            duration: None,
        },
        config: ParticleConfig {
            rate,
            burst,
            lifetime: 2.,
            lifetime_spread: 0.6,
            seed: sequence,
            velocity: [12., 15.],
            spread: [50., 40.],
            acceleration: [0., 12.],
            size: 8.,
            size_spread: 4.,
            size_end: Some(1.),
            size_curve: None,
            opacity_curve: None,
            angle: 25.,
            angle_spread: 180.,
            radial_speed: 32.,
            radial_spread: 12.,
            direction: 0.,
            direction_spread: 180.,
            damping: 0.4,
            opacity: [1., 0.],
            spin: 20.,
            spin_spread: 35.,
        },
    }
}
fn node(emissions: &[ParticleEmission]) -> ParticleNode {
    ParticleNode {
        source: "sprite.png".into(),
        origin: None,
        seed: 0,
        size_scale: 1.,
        time: 0.,
        batches: emissions.iter().cloned().collect(),
    }
}
fn compare(sampler: &mut ParticleSampler, node: &ParticleNode) {
    let expected: Vec<_> = node.samples().collect();
    let mut actual = Vec::new();
    sampler.for_each(node, |sprite| actual.push(sprite));
    assert_eq!(actual, expected);
}

#[test]
fn cached_births_preserve_motion_order_jumps_pause_and_replacements() {
    let emissions = [emission(1, 200, 180.), emission(2, 150, 200.)];
    let mut node = node(&emissions);
    let mut sampler = ParticleSampler::default();
    for time in [0., 0.016, 0.5, 1.5, 2.5, 3.5, 1e6, 0.1] {
        node.time = time;
        node.size_scale = 2.;
        compare(&mut sampler, &node);
    }
    let mut paused = emissions[0].clone();
    paused.paused = true;
    paused.frame.elapsed = 0.4;
    paused.config.seed = 9;
    paused.frame.extent = [42., 13.];
    node.batches = [paused].into_iter().collect();
    compare(&mut sampler, &node);
    node.time += 1e6;
    compare(&mut sampler, &node);
}

#[test]
fn oversize_populations_keep_a_rolling_prefix() {
    let mut node = node(&[emission(1, 0, 1_000.)]);
    let mut sampler = ParticleSampler::default();
    node.time = 4.;
    compare(&mut sampler, &node);
    let cache = sampler.0.as_ref().unwrap();
    let before: Vec<_> = cache.births.iter().map(|b| b.index).collect();
    node.time += 0.016;
    compare(&mut sampler, &node);
    let cache = sampler.0.as_ref().unwrap();
    let retained = before
        .iter()
        .zip(&cache.births)
        .filter(|(old, new)| **old == new.index)
        .count();
    assert!(retained >= cache.births.len() - 17);
}

//! Immutable native projection of scalar curve keys. Shared across retained views.
use std::sync::Arc;
/// Curve keys in author order, shared by emissions and views.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParticleCurve(Arc<[[f64; 6]]>);
impl ParticleCurve {
    /// Create a curve from validated scalar keys.
    pub fn new(keys: Vec<[f64; 6]>) -> Self {
        Self(keys.into())
    }

    pub fn sample(&self, time: f64) -> f64 {
        let keys = &self.0;
        let after = keys.partition_point(|key| key[0] <= time);
        if after == 0 {
            return keys[0][1];
        }
        let [start, value, mode, a, b, c] = keys[after - 1];
        if after == keys.len() || start == time || mode == 1. {
            return value;
        }
        let next = keys[after];
        let progress = (time - start) / (next[0] - start);
        if mode == 0. {
            value * (1. - progress) + next[1] * progress
        } else {
            ((a * progress + b) * progress + c) * progress + value
        }
    }
}

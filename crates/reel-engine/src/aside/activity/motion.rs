//! Native track data. The rooted action owns the target, references and custom curves.
//! A resolved source is only a weak identity after script rebinding.
use super::*;
use action::Kind;
use action::motion::driver;
use smallvec::SmallVec;

pub(super) struct Track {
    pub property: PropertyId,
    reference: Value,
    explicit: Option<f64>,
    start: f64,
    end: f64,
    pub velocity: f64,
    source: Option<PropertyId>,
}

#[derive(Clone, Copy)]
enum Curve {
    Builtin(easing::Easing),
    Custom(Value),
}

impl Curve {
    fn decode(value: Value) -> Self {
        match value.as_int() {
            Some(code) => Self::Builtin(easing::Easing::from_code(code)),
            None => Self::Custom(value),
        }
    }

    fn sample(self, heap: &Heap, fraction: f64) -> Result<f64, AdapterError> {
        if fraction == 0. || fraction == 1. {
            return Ok(fraction);
        }
        match self {
            Self::Builtin(curve) => Ok(curve.sample(fraction)),
            Self::Custom(value) => {
                let sample = aside_std::sample_curve(heap, value, fraction)?;
                if !sample.is_finite() {
                    return Err(AdapterError::Input("tween curve sample must be finite"));
                }
                Ok(sample)
            }
        }
    }
}

struct Key {
    time: f64,
    curve: Curve,
}

enum Sampler {
    Tween(Curve),
    Keyframes { keys: Vec<Key>, values: Vec<f64> },
    Driver(driver::Driver),
}

pub(super) struct Motion {
    target: Value,
    pub tracks: Vec<Track>,
    sampler: Sampler,
}

fn same(a: PropertyId, b: PropertyId) -> bool {
    a.field == b.field && a.host.same_bits(b.host)
}

impl Motion {
    pub fn decode(
        heap: &Heap,
        stage: &StageBinding,
        action: Value,
        kind: Kind,
    ) -> Result<Self, AdapterError> {
        let target = payload(heap, action, TARGET)?;
        stage.motion_target(heap, target)?;
        let goals = payload(heap, action, GOALS)?;
        let parameters = payload(heap, action, PARAMETERS)?;
        let fields = heap.sequence_len(goals)?;
        let mut tracks = Vec::with_capacity(fields as usize / action::GOAL_LEN);
        let mut writers = SmallVec::<[PropertyId; 4]>::new();
        for index in (0..fields).step_by(action::GOAL_LEN) {
            let reference = heap.sequence_get(goals, index)?;
            let field = graph::field_id(heap, reference)?;
            let explicit = heap.sequence_get(goals, index + 1)?.as_float();
            let end = stage::number(heap, heap.sequence_get(goals, index + 2)?)?;
            let property = PropertyId {
                host: target,
                field,
            };
            let (source, writable) = heap.property_source(property)?;
            if !writable {
                return Err(HeapError::ReadOnly.into());
            }
            if writers.iter().any(|&writer| same(writer, source)) {
                return Err(AdapterError::Input(
                    "parallel branches write the same property",
                ));
            }
            writers.push(source);
            tracks.push(Track {
                property,
                reference,
                explicit,
                start: 0.,
                end,
                velocity: 0.,
                source: None,
            });
        }
        let sampler = match kind {
            Kind::Tween => Sampler::Tween(Curve::decode(parameters)),
            Kind::Keyframes => {
                let rows = heap.sequence_len(parameters)?;
                let mut keys = Vec::with_capacity(rows as usize);
                let mut values = Vec::with_capacity(rows as usize * tracks.len());
                for row in 0..rows {
                    let frame = heap.sequence_get(parameters, row)?;
                    keys.push(Key {
                        time: heap.sequence_get(frame, 0)?.as_float().unwrap(),
                        curve: Curve::decode(heap.sequence_get(frame, 1)?),
                    });
                    for channel in 0..tracks.len() {
                        values.push(
                            heap.sequence_get(frame, channel as u32 + 2)?
                                .as_float()
                                .unwrap(),
                        );
                    }
                }
                Sampler::Keyframes { keys, values }
            }
            Kind::Blend | Kind::Spring => {
                Sampler::Driver(driver::Driver::decode(heap, action, kind)?)
            }
            _ => unreachable!(),
        };
        Ok(Self {
            target,
            tracks,
            sampler,
        })
    }

    pub fn status(&self, heap: &Heap, activity: Value) -> Option<State> {
        if heap.property_fields(self.target).is_err()
            || matches!(&self.sampler, Sampler::Driver(driver) if driver.check(heap).is_err())
        {
            return Some(State::Cancelled);
        }
        for track in &self.tracks {
            if track.reference.as_int().is_none() && heap.property_ref(track.reference).is_err() {
                return Some(State::Cancelled);
            }
            if track.source.is_some()
                && !heap
                    .property_claim(track.property)
                    .is_ok_and(|claim| claim.same_bits(activity))
            {
                return Some(State::Stopped);
            }
        }
        None
    }

    // Validate the entire segment before releasing any other writer. A prior
    // segment can change both the numeric constraints and the resolved aliases.
    pub fn prepare(
        &mut self,
        heap: &mut Heap,
        activity: Value,
    ) -> Result<SmallVec<[Value; 2]>, AdapterError> {
        // A delayed driver can observe new input values without a binding change.
        if let Sampler::Driver(driver) = &self.sampler {
            driver.check(heap)?;
        }
        let mut displaced = SmallVec::new();
        for i in 0..self.tracks.len() {
            let track = &self.tracks[i];
            let property = track.property;
            if let Some(explicit) = track.explicit {
                heap.validate_property_write(property, Value::float(explicit))?;
            } else {
                stage::number(heap, heap.host_property(property)?)?;
            }
            heap.validate_property_write(property, Value::float(track.end))?;
            let source = heap.property_source(property)?.0;
            let owner = heap.prepare_property_claim(source)?;
            if !same(source, property) {
                heap.prepare_property_claim(property)?;
            }
            if owner.same_bits(activity)
                || self.tracks[..i]
                    .iter()
                    .any(|other| same(other.source.unwrap(), source))
            {
                return Err(AdapterError::Input(
                    "parallel branches write the same property",
                ));
            }
            if present(owner) && !displaced.iter().any(|old: &Value| old.same_bits(owner)) {
                displaced.push(owner);
            }
            self.tracks[i].source = Some(source);
        }
        Ok(displaced)
    }

    pub fn start(
        &mut self,
        heap: &mut Heap,
        activity: Value,
        immediate: bool,
    ) -> Result<(), AdapterError> {
        for track in &mut self.tracks {
            let source = track.source.unwrap();
            heap.set_property_claim(source, activity)?;
            if !same(source, track.property) {
                heap.set_property_claim(track.property, activity)?;
            }
            track.velocity = 0.;
            track.start = if let Some(start) = track.explicit {
                if !immediate {
                    heap.write_host_property(track.property, Value::float(start), false)?;
                }
                start
            } else {
                stage::number(heap, heap.host_property(track.property)?)?
            };
        }
        Ok(())
    }

    pub fn release(&mut self, heap: &mut Heap, activity: Value) -> Result<(), AdapterError> {
        for track in &mut self.tracks {
            let Some(source) = track.source.take() else {
                continue;
            };
            for property in std::iter::once(source)
                .chain((!same(source, track.property)).then_some(track.property))
            {
                if heap
                    .property_claim(property)
                    .is_ok_and(|owner| owner.same_bits(activity))
                {
                    heap.set_property_claim(property, Value::NULL)?;
                }
            }
        }
        Ok(())
    }

    pub fn sample(
        &mut self,
        heap: &mut Heap,
        start: &mut f64,
        time: f64,
        duration: f64,
        end: bool,
        earlier_driver: bool,
    ) -> Result<bool, AdapterError> {
        let elapsed = (time - *start).max(0.);
        let mut endpoints = None;
        let t = match &self.sampler {
            Sampler::Driver(driver) => {
                *start = time;
                return driver.sample(heap, &mut self.tracks, elapsed, earlier_driver);
            }
            _ if end || duration == 0. => 1.,
            Sampler::Tween(curve) => curve.sample(heap, (elapsed / duration).min(1.))?,
            Sampler::Keyframes { keys, values } => {
                let i = keys
                    .partition_point(|key| key.time <= elapsed)
                    .min(keys.len() - 1);
                let left = &keys[i - 1];
                let right = &keys[i];
                endpoints = Some(values[(i - 1) * self.tracks.len()..].split_at(self.tracks.len()));
                right.curve.sample(
                    heap,
                    ((elapsed - left.time) / (right.time - left.time)).min(1.),
                )?
            }
        };
        for (channel, track) in self.tracks.iter().enumerate() {
            let (a, b) =
                endpoints.map_or((track.start, track.end), |(l, r)| (l[channel], r[channel]));
            let value = Value::float(if t == 1. { b } else { a * (1. - t) + b * t });
            if !value.same_bits(heap.host_property(track.property)?) {
                heap.write_host_property(track.property, value, false)?;
            }
        }
        Ok(false)
    }
}

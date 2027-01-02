//! Native track data. The rooted action owns the target, references and custom curves.
//! A resolved source is only a weak identity after script rebinding.
use super::*;
use action::Kind;
use action::motion::driver;
use smallvec::SmallVec;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::aside::activity) enum TrackKind {
    Scalar,
    Color,
    Rgb { nonnegative: bool },
}

impl TrackKind {
    pub(in crate::aside::activity) fn for_property_name(name: Option<&str>) -> Self {
        match name {
            Some(
                "color"
                | "background"
                | "border_color"
                | "text_outline_color"
                | "text_shadow_color",
            ) => Self::Color,
            Some("brightness") => Self::Rgb { nonnegative: true },
            Some("color_offset") => Self::Rgb { nonnegative: false },
            _ => Self::Scalar,
        }
    }

    pub(in crate::aside::activity) fn normalize(
        self,
        heap: &Heap,
        value: Value,
    ) -> Result<Value, AdapterError> {
        match self {
            Self::Scalar => Ok(Value::float(stage::number(heap, value)?)),
            Self::Color => {
                stage::color(heap, value)?;
                Ok(value)
            }
            Self::Rgb { nonnegative } => {
                let rgb = stage::drawing_rgb(heap, value, nonnegative)?;
                if matches!(value.tag(), ValueTag::Int | ValueTag::Float) {
                    Ok(Value::float(f64::from(rgb[0])))
                } else {
                    Ok(value)
                }
            }
        }
    }

    pub(in crate::aside::activity) fn decode_value(
        self,
        heap: &Heap,
        value: Value,
    ) -> Result<TrackValue, AdapterError> {
        match self {
            Self::Scalar => Ok(TrackValue::Scalar(stage::number(heap, value)?)),
            Self::Color => {
                let [r, g, b, a] = stage::color(heap, value)?;
                Ok(TrackValue::Color([
                    f64::from(r),
                    f64::from(g),
                    f64::from(b),
                    f64::from(a),
                ]))
            }
            Self::Rgb { nonnegative } => {
                let [r, g, b] = stage::drawing_rgb(heap, value, nonnegative)?;
                Ok(TrackValue::Rgb([f64::from(r), f64::from(g), f64::from(b)]))
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::aside::activity) enum TrackValue {
    Scalar(f64),
    Color([f64; 4]),
    Rgb([f64; 3]),
}

fn format_hex_color(rgba: [u8; 4], buf: &mut [u8; 9]) -> &str {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    buf[0] = b'#';
    let len = if rgba[3] == 255 { 7 } else { 9 };
    for (i, &byte) in rgba.iter().take((len - 1) / 2).enumerate() {
        buf[1 + i * 2] = HEX[(byte >> 4) as usize];
        buf[2 + i * 2] = HEX[(byte & 0x0f) as usize];
    }
    std::str::from_utf8(&buf[..len]).unwrap()
}

impl TrackValue {
    fn lerp(self, other: Self, t: f64) -> Self {
        if t == 1. {
            return other;
        }
        let inv = 1. - t;
        match (self, other) {
            (Self::Scalar(a), Self::Scalar(b)) => Self::Scalar(a * inv + b * t),
            (Self::Color(a), Self::Color(b)) => Self::Color([
                a[0] * inv + b[0] * t,
                a[1] * inv + b[1] * t,
                a[2] * inv + b[2] * t,
                a[3] * inv + b[3] * t,
            ]),
            (Self::Rgb(a), Self::Rgb(b)) => Self::Rgb([
                a[0] * inv + b[0] * t,
                a[1] * inv + b[1] * t,
                a[2] * inv + b[2] * t,
            ]),
            _ => unreachable!("mismatched track value kinds"),
        }
    }

    fn write_if_changed(self, heap: &mut Heap, property: PropertyId) -> Result<(), AdapterError> {
        let current = heap.host_property(property)?;
        match self {
            Self::Scalar(n) => {
                let value = Value::float(n);
                if !value.same_bits(current) {
                    heap.write_host_property(property, value, false)?;
                }
            }
            Self::Color(rgba) => {
                let bytes = [
                    rgba[0].round().clamp(0., 255.) as u8,
                    rgba[1].round().clamp(0., 255.) as u8,
                    rgba[2].round().clamp(0., 255.) as u8,
                    rgba[3].round().clamp(0., 255.) as u8,
                ];
                if stage::color(heap, current).ok() != Some(bytes) {
                    let mut buf = [0u8; 9];
                    let text = format_hex_color(bytes, &mut buf);
                    let value = heap.alloc_string(text)?;
                    heap.write_host_property(property, value, false)?;
                }
            }
            Self::Rgb(rgb) => {
                let next_f32 = [rgb[0] as f32, rgb[1] as f32, rgb[2] as f32];
                if !next_f32.iter().all(|c| c.is_finite()) {
                    return Err(AdapterError::Input(
                        "color adjustment needs finite float32 values",
                    ));
                }
                if stage::drawing_rgb(heap, current, false).ok() != Some(next_f32) {
                    let value = if rgb[0] == rgb[1] && rgb[1] == rgb[2] {
                        Value::float(rgb[0])
                    } else {
                        heap.alloc_tuple(&[
                            Value::float(rgb[0]),
                            Value::float(rgb[1]),
                            Value::float(rgb[2]),
                        ])?
                    };
                    heap.write_host_property(property, value, false)?;
                }
            }
        }
        Ok(())
    }
}

pub(super) struct Track {
    pub property: PropertyId,
    reference: Value,
    kind: TrackKind,
    explicit: Option<TrackValue>,
    explicit_value: Option<Value>,
    start: TrackValue,
    end: TrackValue,
    end_value: Value,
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
    Keyframes {
        keys: Vec<Key>,
        values: Vec<TrackValue>,
    },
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
            let prop_name = stage.animation_property_name(heap, target, field)?;
            let track_kind = TrackKind::for_property_name(prop_name);
            let raw_explicit = heap.sequence_get(goals, index + 1)?;
            let (explicit, explicit_value) = if raw_explicit.tag() == ValueTag::Null {
                (None, None)
            } else {
                (
                    Some(track_kind.decode_value(heap, raw_explicit)?),
                    Some(raw_explicit),
                )
            };
            let end_value = heap.sequence_get(goals, index + 2)?;
            let end = track_kind.decode_value(heap, end_value)?;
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
                kind: track_kind,
                explicit,
                explicit_value,
                start: end,
                end,
                end_value,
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
                    for (channel, track) in tracks.iter().enumerate() {
                        let raw = heap.sequence_get(frame, channel as u32 + 2)?;
                        values.push(track.kind.decode_value(heap, raw)?);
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
            if let Some(explicit_val) = track.explicit_value {
                heap.validate_property_write(property, explicit_val)?;
            } else {
                track
                    .kind
                    .decode_value(heap, heap.host_property(property)?)?;
            }
            heap.validate_property_write(property, track.end_value)?;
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
            track.start = if let Some((start, start_val)) = track.explicit.zip(track.explicit_value)
            {
                if !immediate {
                    heap.write_host_property(track.property, start_val, false)?;
                }
                start
            } else {
                track
                    .kind
                    .decode_value(heap, heap.host_property(track.property)?)?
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
            a.lerp(b, t).write_if_changed(heap, track.property)?;
        }
        Ok(false)
    }
}

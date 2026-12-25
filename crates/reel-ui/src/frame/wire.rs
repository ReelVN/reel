//! Snapshot adapters for portable drawing types supplied by Imaging.
use super::*;
use crate::kurbo::BezPath;

pub(super) fn save_clip<C: std::borrow::Borrow<Clip>, S: Serializer>(
    clip: &C,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    ClipDef::serialize(clip.borrow(), serializer)
}

pub(super) fn load_clip<'de, C: From<Clip>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<C, D::Error> {
    ClipDef::deserialize(deserializer).map(C::from)
}

// Files carry payloads in command order. Payload indices never cross the wire.
impl Serialize for Commands<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl Serialize for Buffer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.view().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Buffer {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        use serde::de::{Error, SeqAccess, Visitor};
        struct Stream;
        impl<'de> Visitor<'de> for Stream {
            type Value = Buffer;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a drawing command sequence")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Buffer, A::Error> {
                let mut commands = Buffer::default();
                while let Some(command) = seq.next_element()? {
                    if commands.ops.len() == u32::MAX as usize {
                        return Err(A::Error::custom("too many drawing commands"));
                    }
                    commands.push(command);
                }
                Ok(commands)
            }
        }
        de.deserialize_seq(Stream)
    }
}
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeSeq};

pub(super) fn origin() -> CommandOrigin {
    CommandOrigin {
        source: 0,
        local: LocalId::None,
        at: retained::error(BuildErrorKind::InvalidRecord).at,
    }
}

pub(super) mod widget {
    use super::*;
    pub fn serialize<S: Serializer>(value: &WidgetId, serializer: S) -> Result<S::Ok, S::Error> {
        value.to_raw().serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<WidgetId, D::Error> {
        let raw = u64::deserialize(deserializer)?;
        if raw == 0 {
            return Err(serde::de::Error::custom("zero widget identity"));
        }
        Ok(WidgetId(raw.try_into().unwrap()))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Composite")]
pub(super) struct CompositeDef {
    pub blend: peniko::BlendMode,
    pub alpha: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Geometry")]
pub(super) enum GeometryDef {
    Rect(Rect),
    RoundedRect(crate::kurbo::RoundedRect),
    Path(BezPath),
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Clip")]
pub(super) enum ClipDef {
    Fill {
        transform: Affine,
        #[serde(with = "GeometryDef")]
        shape: Geometry,
        fill_rule: peniko::Fill,
    },
    Stroke {
        transform: Affine,
        #[serde(with = "GeometryDef")]
        shape: Geometry,
        stroke: Stroke,
    },
}

pub(super) mod optional_clip {
    use super::*;
    #[derive(Serialize)]
    struct Ref<'a>(#[serde(with = "ClipDef")] &'a Clip);
    #[derive(Deserialize)]
    struct Owned(#[serde(with = "ClipDef")] Clip);
    pub fn serialize<S: Serializer>(
        value: &Option<Clip>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.as_ref().map(Ref).serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Clip>, D::Error> {
        Ok(Option::<Owned>::deserialize(deserializer)?.map(|value| value.0))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Filter")]
enum FilterDef {
    Flood {
        color: peniko::Color,
    },
    Blur {
        std_deviation_x: f64,
        std_deviation_y: f64,
    },
    DropShadow {
        dx: f64,
        dy: f64,
        std_deviation_x: f64,
        std_deviation_y: f64,
        color: peniko::Color,
    },
    Offset {
        dx: f64,
        dy: f64,
    },
}

pub(super) mod filters {
    use super::*;
    #[derive(Serialize)]
    struct Ref<'a>(#[serde(with = "FilterDef")] &'a Filter);
    #[derive(Deserialize)]
    struct Owned(#[serde(with = "FilterDef")] Filter);
    pub fn serialize<S: Serializer>(value: &[Filter], serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(value.len()))?;
        for filter in value {
            seq.serialize_element(&Ref(filter))?;
        }
        seq.end()
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Filter>, D::Error> {
        Ok(Vec::<Owned>::deserialize(deserializer)?
            .into_iter()
            .map(|v| v.0)
            .collect())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "record::Glyph")]
struct GlyphDef {
    id: u32,
    x: f32,
    y: f32,
}

pub(super) mod glyphs {
    use super::*;
    #[derive(Serialize)]
    struct Ref<'a>(#[serde(with = "GlyphDef")] &'a record::Glyph);
    #[derive(Deserialize)]
    struct Owned(#[serde(with = "GlyphDef")] record::Glyph);
    pub fn serialize<S: Serializer>(
        value: &[record::Glyph],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(value.len()))?;
        for glyph in value {
            seq.serialize_element(&Ref(glyph))?;
        }
        seq.end()
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<record::Glyph>, D::Error> {
        Ok(Vec::<Owned>::deserialize(deserializer)?
            .into_iter()
            .map(|v| v.0)
            .collect())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "imaging::BlurredRoundedRect")]
pub(super) struct BlurredRectDef {
    transform: Affine,
    rect: Rect,
    color: peniko::Color,
    radius: f64,
    std_dev: f64,
    #[serde(with = "CompositeDef")]
    composite: Composite,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "MaskMode")]
pub(super) enum MaskModeDef {
    Alpha,
    Luminance,
}

pub(super) mod mask_program {
    use super::*;
    use crate::stage::{MaskOp, MaskProgram};
    pub fn serialize<S: Serializer>(
        value: &Arc<MaskProgram>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        (
            value.sources(),
            value.operations(),
            value.is_image_threshold(),
        )
            .serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<MaskProgram>, D::Error> {
        let (sources, ops, threshold): (Vec<Arc<str>>, Vec<MaskOp>, bool) =
            Deserialize::deserialize(deserializer)?;
        if threshold {
            if sources.len() != 1 || sources[0].is_empty() {
                return Err(serde::de::Error::custom("invalid image mask"));
            }
            let program = MaskProgram::image(sources[0].clone());
            if program.operations() != ops {
                return Err(serde::de::Error::custom(
                    "invalid image threshold operations",
                ));
            }
            Ok(program)
        } else {
            MaskProgram::new(ops, sources).map_err(serde::de::Error::custom)
        }
    }
}

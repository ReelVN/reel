//! Retained picture bytes with validated, owned planes on decode.
use super::{Yuv420Image, Yuv420Layout, Yuv420Storage, YuvColor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
#[serde(rename(serialize = "Ref", deserialize = "Owned"))]
struct Picture<Planes> {
    size: [u32; 2],
    color: YuvColor,
    layout: Yuv420Layout,
    row_strides: [u32; 3],
    planes: Planes,
}

#[derive(Debug)]
struct OwnedPlanes(Vec<Vec<u8>>);

impl Yuv420Storage for OwnedPlanes {
    fn plane(&self, index: usize) -> &[u8] {
        &self.0[index]
    }
}

impl Serialize for Yuv420Image {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut planes = [&[][..]; 3];
        let planes = &mut planes[..self.plane_count()];
        for (index, plane) in planes.iter_mut().enumerate() {
            *plane = self.plane(index);
        }
        Picture {
            size: self.size,
            color: self.color,
            layout: self.layout,
            row_strides: self.row_strides,
            planes: &*planes,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Yuv420Image {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let picture = Picture::<Vec<Vec<u8>>>::deserialize(deserializer)?;
        if picture.planes.len() != picture.layout.plane_count() {
            return Err(serde::de::Error::custom(
                "invalid retained video plane count",
            ));
        }
        Self::with_layout(
            picture.size,
            picture.color,
            picture.layout,
            picture.row_strides,
            Arc::new(OwnedPlanes(picture.planes)),
        )
        .map_err(|error| serde::de::Error::custom(format!("invalid retained video: {error:?}")))
    }
}

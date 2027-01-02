//! Coordinate mapping shared by all RGBA8 image producers and renderers.

/// Transfer function of the source color channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorEncoding {
    /// Source channels use the sRGB transfer function.
    Srgb,
    /// Source channels are linear numeric values.
    Linear,
}

/// The authored canvas, scaled raster and retained rectangle. All offsets
/// are measured from the top left of the scaled, untrimmed image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImageLayout {
    /// Extent used by layout, source rectangles, slices and input.
    pub logical_size: [u32; 2],
    /// Scaled dimensions before transparent margins were removed.
    pub scaled_size: [u32; 2],
    /// Origin of retained pixels in the scaled canvas.
    pub trim: [u32; 2],
    /// Width and height of the decoded WebP or producer pixels.
    pub storage_size: [u32; 2],
}

impl ImageLayout {
    /// No scaling or cropping, as for a video frame or generated UI image.
    pub const fn identity(size: [u32; 2]) -> Self {
        Self {
            logical_size: size,
            scaled_size: size,
            trim: [0; 2],
            storage_size: size,
        }
    }

    /// Byte count before the first RIFF byte.
    pub const PREFIX: usize = 20;

    /// Encode the four geometry fields and untrimmed raster dimensions.
    pub fn prefix(self) -> Option<[u8; Self::PREFIX]> {
        let mut bytes = [0; Self::PREFIX];
        for (field, value) in bytes
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(self.logical_size.into_iter().chain(self.trim))
        {
            field.copy_from_slice(&value.to_le_bytes());
        }
        for (field, value) in bytes[16..]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(self.scaled_size)
        {
            field.copy_from_slice(&u16::try_from(value).ok()?.to_le_bytes());
        }
        Some(bytes)
    }

    /// Admit the exported prefix against the dimensions read from WebP.
    pub fn from_prefix(bytes: &[u8], storage_size: [u32; 2]) -> Option<Self> {
        let prefix = bytes.get(..Self::PREFIX)?;
        let field = |i: usize| u32::from_le_bytes(prefix[i..i + 4].try_into().unwrap());
        let logical_size = [field(0), field(4)];
        let trim = [field(8), field(12)];
        let scaled_size = [field(16) & 0xffff, field(16) >> 16];
        let layout = Self {
            logical_size,
            scaled_size,
            trim,
            storage_size,
        };
        layout.valid().then_some(layout)
    }

    /// True when the stored rectangle fits the complete scaled canvas.
    pub fn valid(self) -> bool {
        !self.logical_size.contains(&0)
            && !self.storage_size.contains(&0)
            && (0..2).all(|i| {
                self.trim[i]
                    .checked_add(self.storage_size[i])
                    .is_some_and(|end| end <= self.scaled_size[i])
            })
    }

    /// Convert a logical pixel interval to normalized texture coordinates.
    pub fn uv_scale(self) -> [f64; 2] {
        std::array::from_fn(|i| {
            f64::from(self.scaled_size[i])
                / f64::from(self.logical_size[i])
                / f64::from(self.storage_size[i])
        })
    }

    /// Normalized coordinates of the original top-left corner.
    pub fn uv_origin(self) -> [f64; 2] {
        std::array::from_fn(|i| -f64::from(self.trim[i]) / f64::from(self.storage_size[i]))
    }
}

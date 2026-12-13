//! Per-image atlas view envelope. The referenced page is a separate Reel texture.
use crate::texture::{ColorEncoding, ImageView};
mod repack;
pub use repack::{RepackedImage, RepackedPiece};

/// One logical image in a shared prepared texture page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedAtlasView {
    /// Logical resource path of the physical page, resolved by the ordinary asset service.
    pub page: String,
    /// Author dimensions and the page-local content rectangle.
    pub image: ImageView,
    /// Original channel encoding for numeric coverage samples.
    pub encoding: ColorEncoding,
    /// Optional mapping for a compact single-image page.
    pub repacked: Option<RepackedImage>,
}
impl PreparedAtlasView {
    /// Fixed signature for the view envelope, independent of the author path.
    pub const MAGIC: &'static [u8; 8] = b"REELATL1";
    const REPACKED_MAGIC: &'static [u8; 8] = b"REELATL2";
    const HEADER_LEN: usize = 40;
    /// Check whether the resource starts with either atlas view signature.
    pub fn recognizes(bytes: &[u8]) -> bool {
        bytes.starts_with(Self::MAGIC) || bytes.starts_with(Self::REPACKED_MAGIC)
    }
    /// Validate the view and encode it as fixed little-endian metadata plus UTF-8 path.
    pub fn encode(&self) -> Result<Vec<u8>, &'static str> {
        self.validate()?;
        let length = u32::try_from(self.page.len()).map_err(|_| "atlas page path too long")?;
        let layout_len = self.repacked.as_ref().map_or(0, RepackedImage::encoded_len);
        let mut bytes = Vec::with_capacity(Self::HEADER_LEN + self.page.len() + layout_len);
        bytes.extend_from_slice(if self.repacked.is_some() {
            Self::REPACKED_MAGIC
        } else {
            Self::MAGIC
        });
        for value in self
            .image
            .logical_size
            .into_iter()
            .chain(self.image.content_origin)
            .chain(self.image.content_size)
            .chain([
                match self.encoding {
                    ColorEncoding::Srgb => 0,
                    ColorEncoding::Linear => 1,
                },
                length,
            ])
        {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(self.page.as_bytes());
        if let Some(layout) = &self.repacked {
            layout.encode(&mut bytes);
        }
        Ok(bytes)
    }
    /// Parse the complete envelope; page bounds are checked when the page resolves.
    pub fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() < Self::HEADER_LEN || !Self::recognizes(bytes) {
            return Err("invalid atlas view header");
        }
        let word = |i: usize| u32::from_le_bytes(bytes[8 + i * 4..12 + i * 4].try_into().unwrap());
        let length = word(7) as usize;
        let rest = &bytes[Self::HEADER_LEN..];
        let (page, tail) = rest
            .split_at_checked(length)
            .ok_or("invalid atlas view path length")?;
        let repacked = if bytes.starts_with(Self::REPACKED_MAGIC) {
            Some(RepackedImage::decode(tail)?)
        } else if tail.is_empty() {
            None
        } else {
            return Err("invalid atlas view path length");
        };
        let encoding = match word(6) {
            0 => ColorEncoding::Srgb,
            1 => ColorEncoding::Linear,
            _ => return Err("invalid atlas view encoding"),
        };
        let result = Self {
            page: std::str::from_utf8(page)
                .map_err(|_| "invalid atlas page path")?
                .to_owned(),
            image: ImageView {
                logical_size: [word(0), word(1)],
                content_origin: [word(2), word(3)],
                content_size: [word(4), word(5)],
            },
            encoding,
            repacked,
        };
        result.validate()?;
        Ok(result)
    }
    fn validate(&self) -> Result<(), &'static str> {
        if self.page.is_empty()
            || self.page.contains(['\\', ':', '\0'])
            || self
                .page
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err("invalid atlas page path");
        }
        if self.image.logical_size.contains(&0)
            || self.image.content_size.contains(&0)
            || (0..2).any(|i| {
                self.image.content_origin[i]
                    .checked_add(self.image.content_size[i])
                    .is_none()
            })
        {
            return Err("invalid atlas view dimensions");
        }
        if let Some(layout) = &self.repacked {
            layout.validate(self.image)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repacked_view_roundtrip_requires_disjoint_interiors_and_gutters() {
        let mut view = PreparedAtlasView {
            page: "__reel/repack/test/page.reel-texture".into(),
            image: ImageView {
                logical_size: [40, 20],
                content_origin: [0, 0],
                content_size: [16, 24],
            },
            encoding: ColorEncoding::Srgb,
            repacked: Some(RepackedImage {
                content_size: [20, 10],
                transposed: true,
                pieces: vec![
                    RepackedPiece {
                        source: [0, 0],
                        size: [6, 8],
                        page: [1, 1],
                    },
                    RepackedPiece {
                        source: [2, 8],
                        size: [7, 12],
                        page: [1, 11],
                    },
                ],
            }),
        };
        let encoded = view.encode().unwrap();
        assert!(encoded.starts_with(b"REELATL2"));
        assert_eq!(PreparedAtlasView::decode(&encoded).unwrap(), view);
        assert!(PreparedAtlasView::decode(&encoded[..encoded.len() - 1]).is_err());
        view.repacked.as_mut().unwrap().pieces[1].page[1] = 10;
        assert!(view.encode().is_err());
    }
    #[test]
    fn view_roundtrip_and_page_bounds() {
        let view = PreparedAtlasView {
            page: "__reel/atlas/key/page.reel-texture".into(),
            image: ImageView {
                logical_size: [31, 17],
                content_origin: [8, 12],
                content_size: [16, 9],
            },
            encoding: ColorEncoding::Srgb,
            repacked: None,
        };
        let data = view.encode().unwrap();
        assert_eq!(PreparedAtlasView::decode(&data).unwrap(), view);
        assert!(view.image.validate([24, 21]).is_ok());
        assert!(view.image.validate([23, 21]).is_err());
        let (scale, offset) = view.image.uv_transform([32, 32]);
        assert_eq!(offset, [0.25, 0.375]);
        assert_eq!(scale, [16.0 / 31.0 / 32.0, 9.0 / 17.0 / 32.0]);
        let mut malformed = data.clone();
        malformed.push(0);
        assert!(PreparedAtlasView::decode(&malformed).is_err());
        assert!(
            PreparedAtlasView {
                page: "../other".into(),
                ..view
            }
            .encode()
            .is_err()
        );
    }
}

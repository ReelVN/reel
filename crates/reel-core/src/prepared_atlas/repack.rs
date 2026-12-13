use crate::texture::ImageView;

/// A disjoint rectangular part of a repacked stage image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepackedPiece {
    /// Top-left in the working image, before placement on the page.
    pub source: [u32; 2],
    /// Interior size in working-image texels.
    pub size: [u32; 2],
    /// Top-left of the interior on the texture page, after the one-texel gutter.
    pub page: [u32; 2],
}

/// Texture-coordinate mapping for a compact single-image page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepackedImage {
    /// Complete source dimensions at export density, in author-axis order.
    pub content_size: [u32; 2],
    /// The working image uses swapped axes for vertical bands.
    pub transposed: bool,
    /// Visible parts that sample the same compact texture page.
    pub pieces: Vec<RepackedPiece>,
}

impl RepackedImage {
    const HEADER_LEN: usize = 12;
    const PIECE_LEN: usize = 24;

    /// Maximum number of quads submitted for one image.
    pub const MAX_PIECES: usize = 12;

    /// Validate disjoint interiors and the sampling gutter around each page part.
    pub fn validate(&self, image: ImageView) -> Result<(), &'static str> {
        let mut source_extent = self.content_size;
        if self.transposed {
            source_extent.swap(0, 1);
        }
        if source_extent.contains(&0)
            || image.content_origin != [0; 2]
            || self.pieces.is_empty()
            || self.pieces.len() > Self::MAX_PIECES
        {
            return Err("invalid repacked image extent or piece count");
        }
        for (index, piece) in self.pieces.iter().enumerate() {
            if piece.size.contains(&0)
                || (0..2).any(|i| {
                    piece.source[i]
                        .checked_add(piece.size[i])
                        .is_none_or(|end| end > source_extent[i])
                        || piece.page[i] == 0
                        || piece.page[i]
                            .checked_add(piece.size[i])
                            .is_none_or(|end| end >= image.content_size[i])
                })
            {
                return Err("invalid repacked image rectangle or gutter");
            }
            for earlier in &self.pieces[..index] {
                let overlap = |a: [u32; 2], b: [u32; 2], pad: u32| {
                    (0..2).all(|i| {
                        u64::from(a[i])
                            < u64::from(b[i]) + u64::from(earlier.size[i]) + u64::from(pad)
                            && u64::from(b[i])
                                < u64::from(a[i]) + u64::from(piece.size[i]) + u64::from(pad)
                    })
                };
                if overlap(piece.source, earlier.source, 0) || overlap(piece.page, earlier.page, 2)
                {
                    return Err("overlapping repacked image rectangles");
                }
            }
        }
        Ok(())
    }

    pub(super) fn encoded_len(&self) -> usize {
        Self::HEADER_LEN + self.pieces.len() * Self::PIECE_LEN
    }

    pub(super) fn encode(&self, bytes: &mut Vec<u8>) {
        for value in self
            .content_size
            .into_iter()
            .chain([u32::from(self.transposed)])
        {
            bytes.extend(value.to_le_bytes());
        }
        for piece in &self.pieces {
            for value in piece.source.into_iter().chain(piece.size).chain(piece.page) {
                bytes.extend(value.to_le_bytes());
            }
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        let (header, pieces) = bytes
            .split_at_checked(Self::HEADER_LEN)
            .ok_or("invalid repacked image header")?;
        let (pieces, tail) = pieces.as_chunks::<{ Self::PIECE_LEN }>();
        if !tail.is_empty() || pieces.len() > Self::MAX_PIECES {
            return Err("invalid repacked image payload length");
        }
        let word =
            |data: &[u8], i: usize| u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap());
        let transposed = match word(header, 2) {
            0 => false,
            1 => true,
            _ => return Err("invalid repacked image axis order"),
        };
        Ok(Self {
            content_size: [word(header, 0), word(header, 1)],
            transposed,
            pieces: pieces
                .iter()
                .map(|p| RepackedPiece {
                    source: [word(p, 0), word(p, 1)],
                    size: [word(p, 2), word(p, 3)],
                    page: [word(p, 4), word(p, 5)],
                })
                .collect(),
        })
    }
}

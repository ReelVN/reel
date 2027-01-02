//! Draw order and index width are shared by the native and WebGPU uploads.
use super::{GpuError, mesh::Mesh, recording_cache::Reference};
use smallvec::SmallVec;
use std::ops::Range;
pub(crate) const MAX_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    U16,
    U32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capacity {
    pub vertices: u64,
    pub indices: u64,
    pub index_format: Format,
}
impl Capacity {
    pub fn bytes(self) -> u64 {
        self.vertices + self.indices
    }
}

pub(crate) struct Entry<T> {
    pub range: Range<u32>,
    pub state: T,
}
pub(crate) struct Batch<T> {
    pub entries: SmallVec<[Entry<T>; 2]>,
    segments: SmallVec<[Reference; 4]>,
    vertices: usize,
    indices: usize,
    bytes: usize,
}
impl<T> Batch<T> {
    pub fn new(mesh: impl Into<Reference>, state: T) -> Result<Self, GpuError> {
        let mesh = mesh.into();
        let mut batch = Self {
            entries: SmallVec::new(),
            segments: SmallVec::new(),
            vertices: 0,
            indices: 0,
            bytes: 0,
        };
        let range = batch.append(mesh)?;
        batch.entries.push(Entry { range, state });
        Ok(batch)
    }
    pub fn full(&self, next: &Mesh) -> bool {
        self.full_bytes(next.bytes())
    }
    pub fn full_bytes(&self, bytes: usize) -> bool {
        self.entries.len() >= 64 || self.bytes.saturating_add(bytes) > MAX_BYTES
    }
    fn append(&mut self, mesh: Reference) -> Result<Range<u32>, GpuError> {
        let end = self
            .indices
            .checked_add(mesh.indices.len())
            .filter(|&n| n <= i32::MAX as usize)
            .ok_or(GpuError::InvalidSize)?;
        let vertices = self
            .vertices
            .checked_add(mesh.vertices.len())
            .filter(|&n| n <= u32::MAX as usize)
            .ok_or(GpuError::InvalidSize)?;
        self.bytes += mesh.bytes();
        self.segments.push(mesh);
        let range = self.indices as u32..end as u32;
        self.vertices = vertices;
        self.indices = end;
        Ok(range)
    }
    pub fn push(&mut self, mesh: impl Into<Reference>, state: T) -> Result<(), GpuError>
    where
        T: PartialEq,
    {
        let merge = self.entries.last().is_some_and(|last| last.state == state);
        let range = self.append(mesh.into())?;
        if merge {
            self.entries.last_mut().unwrap().range.end = range.end;
        } else {
            self.entries.push(Entry { range, state });
        }
        Ok(())
    }

    /// Write contiguous vertices and rebased indices into the frame upload.
    pub fn pack(&self, bytes: &mut [u8]) {
        let size = self.capacity();
        let (mut vertices, mut indices) = bytes.split_at_mut(size.vertices as usize);
        let mut base = 0u32;
        match size.index_format {
            Format::U16 => {
                for mesh in &self.segments {
                    let data = bytemuck::cast_slice(&mesh.vertices);
                    let (output, rest) = vertices.split_at_mut(data.len());
                    output.copy_from_slice(data);
                    vertices = rest;
                    let (dst, rest) = indices.split_at_mut(mesh.indices.len() * 2);
                    for (slot, &index) in dst.as_chunks_mut::<2>().0.iter_mut().zip(&mesh.indices) {
                        *slot = ((base + index) as u16).to_le_bytes();
                    }
                    indices = rest;
                    base += mesh.vertices.len() as u32;
                }
            }
            Format::U32 => {
                for mesh in &self.segments {
                    let data = bytemuck::cast_slice(&mesh.vertices);
                    let (output, rest) = vertices.split_at_mut(data.len());
                    output.copy_from_slice(data);
                    vertices = rest;
                    let (dst, rest) = indices.split_at_mut(mesh.indices.len() * 4);
                    for (slot, &index) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&mesh.indices) {
                        *slot = (base + index).to_le_bytes();
                    }
                    indices = rest;
                    base += mesh.vertices.len() as u32;
                }
            }
        }
        indices.fill(0);
    }

    pub fn capacity(&self) -> Capacity {
        let narrow = self.vertices <= usize::from(u16::MAX) + 1;
        Capacity {
            vertices: (self.vertices * size_of::<super::mesh::Vertex>()) as u64,
            indices: if narrow {
                (self.indices.div_ceil(2) * 4) as u64
            } else {
                (self.indices * 4) as u64
            },
            index_format: if narrow { Format::U16 } else { Format::U32 },
        }
    }
}

#[test]
fn packing_rebases_adjacent_meshes_at_the_u16_boundary() {
    use reel_ui::kurbo::Rect;
    for n in [65_536, 65_537] {
        let mut first = Mesh::new();
        first.quad(Rect::new(1., 1., 3., 3.), Rect::ZERO).unwrap();
        first.vertices.resize(n - 4, first.vertices[0]);
        first.indices = smallvec::smallvec![0, 1, (n - 5) as u32];
        let mut second = Mesh::new();
        second.quad(Rect::new(4., 5., 6., 7.), Rect::ZERO).unwrap();
        let last = second
            .indices
            .iter()
            .map(|&i| i + (n - 4) as u32)
            .collect::<Vec<_>>();
        let mut batch = Batch::new(first, 1).unwrap();
        assert!(batch.full(&second));
        batch.push(second, 2).unwrap();
        let capacity = batch.capacity();
        let mut bytes = vec![255; capacity.bytes() as usize];
        batch.pack(&mut bytes);
        let packed = &bytes[capacity.vertices as usize..];
        let mut expected = vec![0, 1, (n - 5) as u32];
        expected.extend(last);
        if n == 65_536 {
            assert_eq!(capacity.index_format, Format::U16);
            expected.push(0);
            assert!(
                packed
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(|b| u16::from_le_bytes(b) as u32)
                    .eq(expected)
            );
        } else {
            assert_eq!(capacity.index_format, Format::U32);
            assert!(
                packed
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_le_bytes)
                    .eq(expected)
            );
        }
    }
}

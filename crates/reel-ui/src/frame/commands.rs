//! Frame storage. Only the append path can mint a payload index.
use super::*;
/// Fixed command header stored in playback order.
pub type FrameOpHeader = FrameCommand<FrameOp<u32, u32, u32, u32>>;
const _: () = assert!(size_of::<FrameOpHeader>() <= 64);
/// A command with its original source location and borrowed payload.
pub type CommandRef<'a> = FrameCommand<OpRef<'a>>;
/// A frame operation read without cloning its payload.
pub type OpRef<'a> = FrameOp<&'a Clip, &'a FrameGroup, &'a FrameContext, &'a FrameDraw>;
#[derive(Debug, Default, Clone)]
pub(crate) struct Buffer {
    pub(super) ops: Vec<FrameOpHeader>,
    pub(super) clips: Vec<Clip>,
    pub(super) groups: Vec<FrameGroup>,
    pub(super) contexts: Vec<FrameContext>,
    pub(super) draws: Vec<FrameDraw>,
}
impl<C, G, T, D> FrameCommand<FrameOp<C, G, T, D>> {
    fn map<A, B, U, V>(
        self,
        clip: impl FnOnce(C) -> A,
        group: impl FnOnce(G) -> B,
        context: impl FnOnce(T) -> U,
        draw: impl FnOnce(D) -> V,
    ) -> FrameCommand<FrameOp<A, B, U, V>> {
        use FrameOp::*;
        let FrameCommand { op, origin } = self;
        let op = match op {
            PushClip(c) => PushClip(clip(c)),
            PushGroup(g) => PushGroup(group(g)),
            PushContext(t) => PushContext(context(t)),
            Draw(d) => Draw(draw(d)),
            PopClip => PopClip,
            PopGroup => PopGroup,
            PopContext => PopContext,
        };
        FrameCommand { origin, op }
    }
}
impl CommandRef<'_> {
    /// Copy the payload for a drawing with independent lifetime and resource bindings.
    pub(super) fn detached_payload(self) -> FrameCommand {
        self.map(Clone::clone, Clone::clone, Clone::clone, Clone::clone)
    }
}
fn append<T>(items: &mut Vec<T>, item: T) -> u32 {
    let index = items.len() as u32;
    items.push(item);
    index
}
impl Buffer {
    pub fn prepare(mut self, [ops, clips, groups, contexts, draws]: [usize; 5]) -> Self {
        fn fit<T>(items: &mut Vec<T>, n: usize) {
            if items.capacity() < n || items.capacity() > n.saturating_mul(2).max(64) {
                *items = Vec::with_capacity(n);
            }
        }
        fit(&mut self.ops, ops);
        fit(&mut self.clips, clips);
        fit(&mut self.groups, groups);
        fit(&mut self.contexts, contexts);
        fit(&mut self.draws, draws);
        self
    }
    pub fn splice_from(&mut self, fragment: &Self, source: u32, fragment_index: usize) {
        let clip_base = self.clips.len() as u32;
        let group_base = self.groups.len() as u32;
        let context_base = self.contexts.len() as u32;
        let draw_base = self.draws.len() as u32;
        self.clips.extend_from_slice(&fragment.clips);
        self.groups.extend_from_slice(&fragment.groups);
        self.contexts.extend_from_slice(&fragment.contexts);
        self.draws.extend_from_slice(&fragment.draws);
        self.ops.extend(fragment.ops.iter().map(|&header| {
            let mut header = header.map(
                |i| i + clip_base,
                |i| i + group_base,
                |i| i + context_base,
                |i| i + draw_base,
            );
            header.origin.source = source;
            header.origin.at.fragment = fragment_index;
            header
        }));
    }
    pub fn push(&mut self, command: FrameCommand) {
        self.ops.push(command.map(
            |v| append(&mut self.clips, v),
            |v| append(&mut self.groups, v),
            |v| append(&mut self.contexts, v),
            |v| append(&mut self.draws, v),
        ));
    }
    pub fn clear(&mut self) {
        self.ops.clear();
        self.clips.clear();
        self.groups.clear();
        self.contexts.clear();
        self.draws.clear();
    }
    pub fn view(&self) -> Commands<'_> {
        Commands {
            ops: &self.ops,
            buffer: self,
        }
    }
    fn read(&self, header: FrameOpHeader) -> CommandRef<'_> {
        header.map(
            |i| &self.clips[i as usize],
            |i| &self.groups[i as usize],
            |i| &self.contexts[i as usize],
            |i| &self.draws[i as usize],
        )
    }
    pub fn layout(&self) -> ([usize; 5], usize) {
        fn stat<T>(v: &Vec<T>) -> (usize, usize) {
            (v.len(), v.capacity() * size_of::<T>())
        }
        let b = self;
        let values = [
            stat(&b.ops),
            stat(&b.clips),
            stat(&b.groups),
            stat(&b.contexts),
            stat(&b.draws),
        ];
        (values.map(|v| v.0), values.iter().map(|v| v.1).sum())
    }
}
/// A contiguous playback range borrowing one immutable frame or mask.
#[derive(Debug, Clone, Copy)]
pub struct Commands<'a> {
    ops: &'a [FrameOpHeader],
    buffer: &'a Buffer,
}
impl<'a> Commands<'a> {
    /// Command headers for structural passes that do not need payloads.
    pub fn headers(self) -> &'a [FrameOpHeader] {
        self.ops
    }
    /// Number of operations.
    pub fn len(self) -> usize {
        self.ops.len()
    }
    /// Whether this range has no operations.
    pub fn is_empty(self) -> bool {
        self.ops.is_empty()
    }
    /// Resolve an operation at a known position in this range.
    pub fn at(self, index: usize) -> CommandRef<'a> {
        self.buffer.read(self.ops[index])
    }
    /// Read an operation if the cursor is in range.
    pub fn get(self, index: usize) -> Option<CommandRef<'a>> {
        self.ops.get(index).map(|&op| self.buffer.read(op))
    }
    /// Borrow a subrange of the same stream.
    pub fn slice(
        mut self,
        range: impl std::slice::SliceIndex<[FrameOpHeader], Output = [FrameOpHeader]>,
    ) -> Self {
        self.ops = &self.ops[range];
        self
    }
    /// Visit resolved commands in paint order.
    pub fn iter(self) -> impl DoubleEndedIterator<Item = CommandRef<'a>> + ExactSizeIterator {
        self.ops.iter().map(move |&op| self.buffer.read(op))
    }
}

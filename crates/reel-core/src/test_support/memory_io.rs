use super::queue::{Queue, QueueUsage, Step};
use crate::{
    budget::{OwnedBytes, QueueLimits},
    identity::{AssetSource, IoId, ResourceVersion},
    io::*,
    request_ids::RequestIds,
    result::{RejectReason, Rejected, Terminal},
    wake::WakeSignal,
};
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct MemoryAsset {
    pub bytes: OwnedBytes,
    pub media_type: Option<String>,
}

enum ReadOp {
    Describe(DescribeRequest),
    Read(ReadRequest),
}

/// Reads exact immutable versions in memory.
/// Driver methods perform memory operations; `poll` itself only drains completions.
pub struct MemoryAssetIo {
    caps: IoCaps,
    assets: BTreeMap<ResourceVersion, MemoryAsset>,
    reads: Queue<ReadOp, IoEvent>,
    ids: RequestIds<IoId>,
    wake: WakeSignal,
}

impl MemoryAssetIo {
    pub fn new(read_queue: QueueLimits, wake: WakeSignal) -> Self {
        Self::with_ids(read_queue, wake, RequestIds::default())
    }
    /// Reuse the service's stream when replacing an adapter with requests still alive.
    pub fn with_ids(read_queue: QueueLimits, wake: WakeSignal, ids: RequestIds<IoId>) -> Self {
        Self {
            caps: IoCaps {
                range_read: true,
                read_queue,
            },
            assets: BTreeMap::new(),
            reads: Queue::new(read_queue, 0),
            ids,
            wake,
        }
    }
    pub fn insert_asset(
        &mut self,
        version: ResourceVersion,
        asset: MemoryAsset,
    ) -> Result<(), Rejected<(ResourceVersion, MemoryAsset)>> {
        if self.assets.contains_key(&version)
            || asset
                .media_type
                .as_ref()
                .is_some_and(|t| t.capacity() > 128)
        {
            return Err(Rejected {
                request: (version, asset),
                reason: RejectReason::invalid(
                    "version already fixed or media type exceeds fixture bound",
                ),
            });
        }
        self.assets.insert(version, asset);
        Ok(())
    }
    pub fn read_usage(&self) -> QueueUsage {
        self.reads.usage()
    }
    /// Installs the notifier used by a fixture's independently polled readers.
    pub fn set_waker(&mut self, wake: WakeSignal) {
        self.wake = wake;
    }
    /// Drains only a reader's terminal records, preserving all other consumers'
    /// queue reservations. Manual completion remains under the fixture driver.
    pub fn poll_selected(
        &mut self,
        out: &mut Vec<IoEvent>,
        limit: usize,
        owns: impl Fn(IoId) -> bool,
    ) {
        self.wake.acknowledge();
        out.extend((0..limit).map_while(|_| self.reads.take_finished(|event| owns(event.id))));
    }

    pub fn complete_next_read(&mut self) -> bool {
        let Some((id, request)) = self.reads.pop(None) else {
            return false;
        };
        let (scope, result) = match request {
            ReadOp::Describe(r) => {
                let result = self.find(&r.resource).map(|(version, a)| {
                    IoPayload::Described(AssetInfo {
                        length: Some(a.bytes.as_slice().len() as u64),
                        range_read: true,
                        seekable: true,
                        version: Some(version.version),
                        media_type: a.media_type.clone(),
                    })
                });
                (r.scope, terminal(result))
            }
            ReadOp::Read(mut r) => {
                let result = self.find(&r.resource).and_then(|(version, a)| {
                    let source = a.bytes.as_slice();
                    let start = r.offset.min(source.len() as u64) as usize;
                    let count = (source.len() - start).min(r.len as usize);
                    r.output
                        .append_zeroed(count)
                        .copy_from_slice(&source[start..start + count]);
                    Ok(IoPayload::Read(ReadResult {
                        bytes: r.output,
                        eof: start + count == source.len(),
                        version: version.version,
                    }))
                });
                (r.scope, terminal(result))
            }
        };
        self.reads.settle(
            id,
            Some(Step::Complete(IoEvent {
                id: IoId(id),
                scope,
                result,
            })),
        );
        self.wake.wake();
        true
    }

    fn find(&self, resource: &AssetSource) -> Result<(&ResourceVersion, &MemoryAsset), IoError> {
        self.assets
            .iter()
            .find(|(version, _)| {
                version.key == resource.key
                    && resource
                        .version
                        .is_none_or(|expected| expected == version.version)
            })
            .ok_or_else(|| IoError {
                code: if self.assets.keys().any(|v| v.key == resource.key) {
                    IoErrorCode::VersionUnavailable
                } else {
                    IoErrorCode::NotFound
                },
                message: "exact resource version unavailable".into(),
            })
    }
}

fn terminal<T>(r: Result<T, IoError>) -> Terminal<T, IoError> {
    match r {
        Ok(p) => Terminal::Completed(p),
        Err(e) => Terminal::Failed(e),
    }
}

impl AssetIo for MemoryAssetIo {
    fn capabilities(&self) -> IoCaps {
        self.caps.clone()
    }
    fn describe(&mut self, request: DescribeRequest) -> Result<IoId, Rejected<DescribeRequest>> {
        let bytes = match request.queue_bytes(size_of::<DescribeRequest>()) {
            Ok(n) => n,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        let priority = request.priority;
        self.ids.accept(request, |id, request| {
            self.reads
                .accept(id.0, request, bytes, priority, None, ReadOp::Describe)
        })
    }
    fn read(&mut self, request: ReadRequest) -> Result<IoId, Rejected<ReadRequest>> {
        if request.offset.checked_add(u64::from(request.len)).is_none() {
            return Err(Rejected {
                request,
                reason: RejectReason::invalid("read range overflow"),
            });
        }
        let bytes = match request.queue_bytes(size_of::<ReadRequest>()) {
            Ok(n) => n,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        let priority = request.priority;
        let deadline = request.deadline.clone();
        self.ids.accept(request, |id, request| {
            self.reads
                .accept(id.0, request, bytes, priority, deadline, ReadOp::Read)
        })
    }
    fn cancel(&mut self, id: IoId) {
        if let Some((_, request)) = self.reads.pop(Some(id.0)) {
            let scope = match request {
                ReadOp::Describe(r) => r.scope,
                ReadOp::Read(r) => r.scope,
            };
            self.reads.settle(
                id.0,
                Some(Step::Complete(IoEvent {
                    id,
                    scope,
                    result: Terminal::Cancelled,
                })),
            );
            self.wake.wake();
        }
    }
    fn poll(&mut self, out: &mut Vec<IoEvent>, limit: usize) {
        out.extend((0..limit).map_while(|_| self.reads.take_finished(|_| true)));
    }
}

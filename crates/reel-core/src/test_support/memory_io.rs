use super::queue::{Queue, QueueUsage};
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
            reads: Queue::new(read_queue),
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
        for _ in 0..limit {
            let Some(event) = self.reads.take_finished(|event| owns(event.id)) else {
                break;
            };
            out.push(event);
        }
    }

    pub fn complete_next_read(&mut self) -> bool {
        let Some(entry) = self.reads.pop() else {
            return false;
        };
        let (scope, completion, result) = match entry.request {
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
                (r.scope, r.completion, terminal(result))
            }
            ReadOp::Read(r) => {
                let result = self.find(&r.resource).and_then(|(version, a)| {
                    let source = a.bytes.as_slice();
                    let start = r.offset.min(source.len() as u64) as usize;
                    let count = (source.len() - start).min(r.len as usize);
                    let mut bytes = Vec::new();
                    bytes.try_reserve_exact(count).map_err(|_| IoError {
                        code: IoErrorCode::OutOfMemory,
                        message: "read allocation failed".into(),
                    })?;
                    if bytes.capacity() as u64 > r.output.bytes() {
                        return Err(IoError {
                            code: IoErrorCode::OutOfMemory,
                            message: "allocator capacity exceeds reservation".into(),
                        });
                    }
                    bytes.extend_from_slice(&source[start..start + count]);
                    Ok(IoPayload::Read(ReadResult {
                        bytes: OwnedBytes::new(bytes, r.output).expect("capacity checked"),
                        eof: start + count == source.len(),
                        version: version.version,
                    }))
                });
                (r.scope, r.completion, terminal(result))
            }
        };
        self.reads.finish(
            IoEvent {
                id: IoId(entry.slot.id()),
                scope,
                result,
                completion,
            },
            entry.slot,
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
        let accepted = self.ids.accept(ReadOp::Describe(request), |id, r| {
            let ReadOp::Describe(ref request) = r else {
                unreachable!()
            };
            let priority = request.priority;
            self.reads.accept(id.0, r, bytes, priority)
        });
        match accepted {
            Ok(id) => Ok(id),
            Err(e) => {
                let ReadOp::Describe(request) = e.request else {
                    unreachable!()
                };
                Err(Rejected {
                    request,
                    reason: e.reason,
                })
            }
        }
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
        let accepted = self.ids.accept(ReadOp::Read(request), |id, r| {
            let ReadOp::Read(ref request) = r else {
                unreachable!()
            };
            let priority = request.priority;
            self.reads.accept(id.0, r, bytes, priority)
        });
        match accepted {
            Ok(id) => Ok(id),
            Err(e) => {
                let ReadOp::Read(request) = e.request else {
                    unreachable!()
                };
                Err(Rejected {
                    request,
                    reason: e.reason,
                })
            }
        }
    }
    fn cancel(&mut self, id: IoId) {
        if let Some(entry) = self.reads.take(id.0) {
            let (scope, completion) = match entry.request {
                ReadOp::Describe(r) => (r.scope, r.completion),
                ReadOp::Read(r) => (r.scope, r.completion),
            };
            self.reads.finish(
                IoEvent {
                    id,
                    scope,
                    result: Terminal::Cancelled,
                    completion,
                },
                entry.slot,
            );
            self.wake.wake();
        }
    }
    fn poll(&mut self, out: &mut Vec<IoEvent>, limit: usize) {
        self.reads.drain(out, limit);
    }
}

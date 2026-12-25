//! Request ownership and diagnostic guards; the recorder owns one active run.
use super::Live;
use crate::performance::{Request, StatusState};
use std::io;

pub(super) struct Active {
    pub request: Request,
    pub live: Option<Live>,
    _wall: Option<reel_core::profile::WallRecording>,
}
impl Active {
    pub(super) fn start(request: Request) -> io::Result<Self> {
        request.validate().map_err(io::Error::other)?;
        std::fs::create_dir_all(&request.output)?;
        let mut active = Self {
            request,
            live: None,
            _wall: None,
        };
        let result = (|| {
            active._wall =
                Some(reel_core::profile::WallRecording::start().ok_or_else(|| {
                    io::Error::other("performance wall recording already active")
                })?);
            active.live = Some(Live::start()?);
            active.request.write_status(StatusState::Running, None)
        })();
        if let Err(error) = result {
            let _ = active
                .request
                .write_status(StatusState::Error, Some(&error.to_string()));
            return Err(error);
        }
        Ok(active)
    }

    pub(super) fn stop(&mut self) {
        drop(self.live.take());
        drop(self._wall.take());
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Model {
    #[default]
    Pending,
    Retry,
    Preparing,
    Idle,
    Blocked,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Draw {
    Current,
    Accepted,
}

/// Device and pixel waits live on the retained frame. Only outstanding
/// model work and exposure of the last accepted image belong here.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Demand {
    pub(crate) model: Model,
    exposed: bool,
}

impl Demand {
    pub(crate) fn idle() -> Self {
        Self {
            model: Model::Idle,
            exposed: false,
        }
    }
    pub(crate) fn invalidate(&mut self) {
        self.model = Model::Pending;
    }
    pub(crate) fn exposed(&mut self) {
        self.exposed = true;
    }
    pub(crate) fn draw(self) -> Option<Draw> {
        match self.model {
            Model::Pending | Model::Retry => Some(Draw::Current),
            Model::Idle if self.exposed => Some(Draw::Current),
            _ if self.exposed => Some(Draw::Accepted),
            _ => None,
        }
    }
    pub(crate) fn refused(&mut self, draw: Draw, has_accepted: bool) {
        self.exposed = false;
        if draw == Draw::Current {
            // Rebuild from the authoritative Stage once. A permanent capacity
            // error must not turn into a redraw loop on an unchanged model.
            if has_accepted && self.model != Model::Retry {
                self.model = Model::Retry;
            } else {
                self.model = Model::Blocked;
                self.exposed = has_accepted;
            }
        }
    }
    pub(crate) fn presented(&mut self, draw: Draw) {
        if draw == Draw::Current {
            self.model = Model::Idle;
        }
        self.exposed = false;
    }
}

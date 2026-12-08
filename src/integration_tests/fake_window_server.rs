use crate::display_geometry::DisplayGeometry;
use crate::window_discovery::DiscoveredWindow;

pub struct FakeWindowServer {
    pub windows: Vec<DiscoveredWindow>,
    pub displays: Vec<DisplayGeometry>,
    pub lag_polls: usize,
}

impl FakeWindowServer {
    pub fn new(windows: Vec<DiscoveredWindow>, displays: Vec<DisplayGeometry>) -> Self {
        Self {
            windows,
            displays,
            lag_polls: 0,
        }
    }

    pub fn inject_lag(&mut self, polls: usize) {
        self.lag_polls = polls;
    }

    pub fn snapshot_windows(&mut self) -> Vec<DiscoveredWindow> {
        if self.lag_polls > 0 {
            self.lag_polls -= 1;
        }
        self.windows.clone()
    }
}

use crate::display_geometry::DisplayGeometry;
use crate::window_transaction_adapter::{
    DisplayTopologyChange, DisplayTopologyFingerprint, capture_display_topology_fingerprint,
    compare_display_topology,
};

#[derive(Debug, Clone, PartialEq)]
pub struct OrchestratorTopologyState {
    pub fingerprint: DisplayTopologyFingerprint,
    pub displays: Vec<DisplayGeometry>,
    pub valid: bool,
    pub invalidation_reason: Option<String>,
}

impl OrchestratorTopologyState {
    pub fn from_displays(
        displays: Vec<DisplayGeometry>,
        baseline: Option<&DisplayTopologyFingerprint>,
    ) -> Self {
        let fingerprint = capture_display_topology_fingerprint(&displays);
        let (valid, invalidation_reason) = if displays.is_empty() {
            (false, Some("no displays available".to_owned()))
        } else if let Some(prev) = baseline {
            match compare_display_topology(prev, &fingerprint) {
                DisplayTopologyChange::Unchanged => (true, None),
                DisplayTopologyChange::Invalidated { reason } => (false, Some(reason.to_owned())),
            }
        } else {
            (true, None)
        };

        Self {
            fingerprint,
            displays,
            valid,
            invalidation_reason,
        }
    }
}

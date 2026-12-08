//! Immutable window snapshots and phase-aware identity validation.
//!
//! This module is pure logic. It does not call CoreGraphics or Accessibility
//! APIs and does not perform window mutations.

use crate::window_discovery::{DiscoveredWindow, WindowBounds};
use crate::window_dry_run::WindowDryRunReport;
use crate::window_peer::{PeerIdentity, ProcessStartTime};

const GEOMETRY_TOLERANCE: f64 = 2.0;

#[derive(Debug, Clone, PartialEq)]
pub struct WindowSnapshot {
    pub window_id: u32,
    pub pid: u32,
    pub owner_name: Option<String>,
    pub title: String,
    pub original_bounds: WindowBounds,
    pub target_bounds: WindowBounds,
    pub expected_identity: Option<PeerIdentity>,
    pub expected_start_time: Option<ProcessStartTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowTransactionPhase {
    Original,
    Target,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    InvalidWindowId,
    InvalidPid,
    MissingTitle,
    InvalidOriginalGeometry,
    InvalidTargetGeometry,
    AmbiguousGeometry,
    IdentityChanged(&'static str),
    GeometryDoesNotMatch(WindowTransactionPhase),
}

impl WindowSnapshot {
    pub fn new(
        original: &DiscoveredWindow,
        target_bounds: WindowBounds,
    ) -> Result<Self, SnapshotError> {
        if original.window_id == 0 {
            return Err(SnapshotError::InvalidWindowId);
        }
        if original.pid == 0 {
            return Err(SnapshotError::InvalidPid);
        }

        let title = original
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .ok_or(SnapshotError::MissingTitle)?;

        if !valid_bounds(&original.bounds) {
            return Err(SnapshotError::InvalidOriginalGeometry);
        }
        if !valid_bounds(&target_bounds) {
            return Err(SnapshotError::InvalidTargetGeometry);
        }

        // Original and target must be distinguishable under the geometry
        // tolerance used by classify_fresh(). Identical geometry is a
        // deliberate no-op and remains valid.
        if !geometries_identical(&original.bounds, &target_bounds)
            && geometry_regions_overlap(&original.bounds, &target_bounds)
        {
            return Err(SnapshotError::AmbiguousGeometry);
        }

        Ok(Self {
            window_id: original.window_id,
            pid: original.pid,
            owner_name: original.owner_name.clone(),
            title: title.to_owned(),
            original_bounds: original.bounds.clone(),
            target_bounds,
            expected_identity: None,
            expected_start_time: None,
        })
    }

    pub fn with_peer_identity(mut self, identity: PeerIdentity) -> Self {
        self.expected_identity = Some(identity);
        self
    }

    pub fn with_start_time(mut self, start_time: ProcessStartTime) -> Self {
        self.expected_start_time = Some(start_time);
        self
    }

    pub fn validate_identity_with_process(
        &self,
        current: &DiscoveredWindow,
        current_identity: Option<&PeerIdentity>,
        current_start_time: Option<&ProcessStartTime>,
    ) -> Result<(), SnapshotError> {
        self.validate_identity(current)?;

        if let Some(expected) = &self.expected_identity {
            match current_identity {
                Some(actual)
                    if actual.pid == expected.pid
                        && actual.pid_version == expected.pid_version
                        && actual.audit_token == expected.audit_token => {}
                _ => {
                    return Err(SnapshotError::IdentityChanged(
                        "peer audit_token/pid_version",
                    ));
                }
            }
        }

        if let Some(expected) = &self.expected_start_time {
            match current_start_time {
                Some(actual) if actual == expected => {}
                _ => {
                    return Err(SnapshotError::IdentityChanged("process start_time"));
                }
            }
        }

        Ok(())
    }

    fn validate_identity(&self, current: &DiscoveredWindow) -> Result<(), SnapshotError> {
        if current.window_id != self.window_id {
            return Err(SnapshotError::IdentityChanged("window ID"));
        }
        if current.pid != self.pid {
            return Err(SnapshotError::IdentityChanged("PID"));
        }
        if current.owner_name != self.owner_name {
            return Err(SnapshotError::IdentityChanged("owner"));
        }
        if current.title.as_deref() != Some(self.title.as_str()) {
            return Err(SnapshotError::IdentityChanged("title"));
        }

        Ok(())
    }

    /// Determine which known stable geometry is currently observed.
    ///
    /// Original is preferred when original and target geometries are equal.
    /// This makes an already-satisfied layout a safe no-op during rollback.
    pub fn classify_fresh(
        &self,
        current: &DiscoveredWindow,
    ) -> Result<WindowTransactionPhase, SnapshotError> {
        self.validate_identity(current)?;

        if geometry_matches(&current.bounds, &self.original_bounds) {
            return Ok(WindowTransactionPhase::Original);
        }

        if geometry_matches(&current.bounds, &self.target_bounds) {
            return Ok(WindowTransactionPhase::Target);
        }

        Err(SnapshotError::GeometryDoesNotMatch(
            WindowTransactionPhase::Original,
        ))
    }

    pub fn validate_fresh(
        &self,
        current: &DiscoveredWindow,
        phase: WindowTransactionPhase,
    ) -> Result<(), SnapshotError> {
        self.validate_identity(current)?;

        // An identical original/target geometry is a deliberate no-op.
        // It is valid as either the requested Original or Target phase.
        if geometries_identical(&self.original_bounds, &self.target_bounds)
            && geometry_matches(&current.bounds, &self.original_bounds)
        {
            return Ok(());
        }

        let observed = self.classify_fresh(current)?;

        if observed != phase {
            return Err(SnapshotError::GeometryDoesNotMatch(phase));
        }

        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotBatchError {
    DuplicateWindowId { window_id: u32 },
    InvalidEntry { index: usize, source: SnapshotError },
}

/// Convert a dry-run report into immutable transaction snapshots.
///
/// Accessibility indices are intentionally discarded: they are only valid
/// for the AX enumeration from which the report was produced.
pub fn snapshots_from_dry_run(
    report: &WindowDryRunReport,
) -> Result<Vec<WindowSnapshot>, SnapshotBatchError> {
    let mut snapshots = Vec::with_capacity(report.entries.len());
    let mut ids = Vec::with_capacity(report.entries.len());

    for (index, entry) in report.entries.iter().enumerate() {
        if ids.contains(&entry.window_id) {
            return Err(SnapshotBatchError::DuplicateWindowId {
                window_id: entry.window_id,
            });
        }

        let discovered = DiscoveredWindow {
            window_id: entry.window_id,
            pid: entry.pid,
            owner_name: if entry.owner_name.is_empty() {
                None
            } else {
                Some(entry.owner_name.clone())
            },
            title: Some(entry.title.clone()),
            bounds: entry.current_bounds.clone(),
        };

        let snapshot = WindowSnapshot::new(&discovered, entry.target_bounds.clone())
            .map_err(|source| SnapshotBatchError::InvalidEntry { index, source })?;

        ids.push(entry.window_id);
        snapshots.push(snapshot);
    }

    Ok(snapshots)
}

fn valid_bounds(bounds: &WindowBounds) -> bool {
    let right = bounds.x + bounds.width;
    let bottom = bounds.y + bounds.height;

    bounds.x.is_finite()
        && bounds.y.is_finite()
        && bounds.width.is_finite()
        && bounds.height.is_finite()
        && right.is_finite()
        && bottom.is_finite()
        && bounds.width > 0.0
        && bounds.height > 0.0
}

fn geometries_identical(left: &WindowBounds, right: &WindowBounds) -> bool {
    left.x == right.x
        && left.y == right.y
        && left.width == right.width
        && left.height == right.height
}

/// Two geometry match regions overlap when every corresponding component
/// differs by no more than twice the matching tolerance.
fn geometry_regions_overlap(left: &WindowBounds, right: &WindowBounds) -> bool {
    let overlap_limit = 2.0 * GEOMETRY_TOLERANCE;

    [
        (left.x, right.x),
        (left.y, right.y),
        (left.width, right.width),
        (left.height, right.height),
    ]
    .iter()
    .all(|(left, right)| (left - right).abs() <= overlap_limit)
}

fn geometry_matches(actual: &WindowBounds, expected: &WindowBounds) -> bool {
    valid_bounds(actual)
        && valid_bounds(expected)
        && [
            (actual.x, expected.x),
            (actual.y, expected.y),
            (actual.width, expected.width),
            (actual.height, expected.height),
        ]
        .iter()
        .all(|(actual, expected)| (actual - expected).abs() <= GEOMETRY_TOLERANCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> WindowBounds {
        WindowBounds {
            x,
            y,
            width,
            height,
        }
    }

    fn window() -> DiscoveredWindow {
        DiscoveredWindow {
            window_id: 123,
            pid: 456,
            owner_name: Some("Minecraft".to_owned()),
            title: Some("Minecraft 1.21.4".to_owned()),
            bounds: bounds(100.0, 80.0, 800.0, 600.0),
        }
    }

    fn snapshot() -> WindowSnapshot {
        WindowSnapshot::new(&window(), bounds(0.0, 24.0, 700.0, 900.0)).unwrap()
    }

    fn dry_run_report(
        entries: Vec<crate::window_dry_run::WindowDryRunEntry>,
    ) -> WindowDryRunReport {
        WindowDryRunReport {
            display_id: 1,
            direction: crate::window_layout::LayoutDirection::Horizontal,
            entries,
        }
    }

    fn dry_run_entry(window_id: u32) -> crate::window_dry_run::WindowDryRunEntry {
        crate::window_dry_run::WindowDryRunEntry {
            window_id,
            pid: 456,
            owner_name: "Minecraft".to_owned(),
            title: "Minecraft 1.21.4".to_owned(),
            current_bounds: bounds(100.0, 80.0, 800.0, 600.0),
            target_bounds: bounds(0.0, 24.0, 700.0, 900.0),
            accessibility_index: 99,
        }
    }

    #[test]
    fn builds_snapshots_from_dry_run_and_discards_ax_index() {
        let report = dry_run_report(vec![dry_run_entry(123)]);
        let snapshots = snapshots_from_dry_run(&report).unwrap();

        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].window_id, 123);
        assert_eq!(snapshots[0].owner_name.as_deref(), Some("Minecraft"));
    }

    #[test]
    fn rejects_duplicate_ids_in_dry_run_report() {
        let report = dry_run_report(vec![dry_run_entry(123), dry_run_entry(123)]);

        assert_eq!(
            snapshots_from_dry_run(&report),
            Err(SnapshotBatchError::DuplicateWindowId { window_id: 123 })
        );
    }

    #[test]
    fn rejects_invalid_dry_run_entry_with_its_index() {
        let mut invalid = dry_run_entry(123);
        invalid.title.clear();
        let report = dry_run_report(vec![dry_run_entry(122), invalid]);

        assert_eq!(
            snapshots_from_dry_run(&report),
            Err(SnapshotBatchError::InvalidEntry {
                index: 1,
                source: SnapshotError::MissingTitle,
            })
        );
    }

    #[test]
    fn classifies_original_geometry_before_target_geometry() {
        let snapshot = WindowSnapshot::new(&window(), bounds(100.0, 80.0, 800.0, 600.0)).unwrap();

        assert_eq!(
            snapshot.classify_fresh(&window()),
            Ok(WindowTransactionPhase::Original)
        );
    }

    #[test]
    fn allows_identical_original_and_target_geometry_as_noop() {
        let original = window();
        let snapshot = WindowSnapshot::new(&original, original.bounds.clone()).unwrap();

        assert_eq!(
            snapshot.classify_fresh(&original),
            Ok(WindowTransactionPhase::Original)
        );
    }

    #[test]
    fn rejects_geometry_regions_with_one_point_overlap() {
        let result = WindowSnapshot::new(&window(), bounds(101.0, 80.0, 800.0, 600.0));

        assert_eq!(result, Err(SnapshotError::AmbiguousGeometry));
    }

    #[test]
    fn rejects_geometry_regions_touching_at_tolerance_boundary() {
        let result = WindowSnapshot::new(&window(), bounds(104.0, 80.0, 800.0, 600.0));

        assert_eq!(result, Err(SnapshotError::AmbiguousGeometry));
    }

    #[test]
    fn allows_geometry_regions_separated_on_one_component() {
        let original = window();
        let target = bounds(105.0, 80.0, 800.0, 600.0);
        let snapshot = WindowSnapshot::new(&original, target.clone()).unwrap();

        assert_eq!(
            snapshot.classify_fresh(&original),
            Ok(WindowTransactionPhase::Original)
        );

        let mut at_target = original;
        at_target.bounds = target;

        assert_eq!(
            snapshot.classify_fresh(&at_target),
            Ok(WindowTransactionPhase::Target)
        );
    }

    #[test]
    fn classifies_target_geometry() {
        let snapshot = snapshot();
        let mut current = window();
        current.bounds = bounds(0.0, 24.0, 700.0, 900.0);

        assert_eq!(
            snapshot.classify_fresh(&current),
            Ok(WindowTransactionPhase::Target)
        );
    }

    #[test]
    fn rejects_intermediate_geometry_during_classification() {
        let snapshot = snapshot();
        let mut current = window();
        current.bounds = bounds(50.0, 40.0, 750.0, 700.0);

        assert_eq!(
            snapshot.classify_fresh(&current),
            Err(SnapshotError::GeometryDoesNotMatch(
                WindowTransactionPhase::Original
            ))
        );
    }

    #[test]
    fn captures_immutable_original_and_target_geometry() {
        let result = snapshot();

        assert_eq!(result.window_id, 123);
        assert_eq!(result.pid, 456);
        assert_eq!(result.original_bounds, bounds(100.0, 80.0, 800.0, 600.0));
        assert_eq!(result.target_bounds, bounds(0.0, 24.0, 700.0, 900.0));
    }

    #[test]
    fn accepts_fresh_original_state() {
        assert!(
            snapshot()
                .validate_fresh(&window(), WindowTransactionPhase::Original)
                .is_ok()
        );
    }

    #[test]
    fn accepts_fresh_target_state() {
        let mut current = window();
        current.bounds = bounds(0.0, 24.0, 700.0, 900.0);

        assert!(
            snapshot()
                .validate_fresh(&current, WindowTransactionPhase::Target)
                .is_ok()
        );
    }

    #[test]
    fn rejects_pid_change() {
        let mut current = window();
        current.pid += 1;

        assert_eq!(
            snapshot().validate_fresh(&current, WindowTransactionPhase::Original),
            Err(SnapshotError::IdentityChanged("PID"))
        );
    }

    #[test]
    fn rejects_owner_change() {
        let mut current = window();
        current.owner_name = Some("Other".to_owned());

        assert_eq!(
            snapshot().validate_fresh(&current, WindowTransactionPhase::Original),
            Err(SnapshotError::IdentityChanged("owner"))
        );
    }

    #[test]
    fn rejects_title_change() {
        let mut current = window();
        current.title = Some("Different window".to_owned());

        assert_eq!(
            snapshot().validate_fresh(&current, WindowTransactionPhase::Original),
            Err(SnapshotError::IdentityChanged("title"))
        );
    }

    #[test]
    fn rejects_geometry_that_matches_neither_phase() {
        let mut current = window();
        current.bounds.x += 10.0;

        assert_eq!(
            snapshot().validate_fresh(&current, WindowTransactionPhase::Original),
            Err(SnapshotError::GeometryDoesNotMatch(
                WindowTransactionPhase::Original
            ))
        );
    }

    #[test]
    fn rejects_invalid_original_geometry() {
        let mut current = window();
        current.bounds.width = 0.0;

        assert_eq!(
            WindowSnapshot::new(&current, bounds(0.0, 0.0, 700.0, 900.0)),
            Err(SnapshotError::InvalidOriginalGeometry)
        );
    }

    #[test]
    fn rejects_invalid_target_geometry() {
        assert_eq!(
            WindowSnapshot::new(&window(), bounds(0.0, 0.0, f64::NAN, 900.0)),
            Err(SnapshotError::InvalidTargetGeometry)
        );
    }

    #[test]
    fn rejects_missing_title() {
        let mut current = window();
        current.title = None;

        assert_eq!(
            WindowSnapshot::new(&current, bounds(0.0, 0.0, 700.0, 900.0)),
            Err(SnapshotError::MissingTitle)
        );
    }

    #[test]
    fn rejects_zero_window_id() {
        let mut current = window();
        current.window_id = 0;

        assert_eq!(
            WindowSnapshot::new(&current, bounds(0.0, 0.0, 700.0, 900.0)),
            Err(SnapshotError::InvalidWindowId)
        );
    }

    #[test]
    fn rejects_zero_pid() {
        let mut current = window();
        current.pid = 0;

        assert_eq!(
            WindowSnapshot::new(&current, bounds(0.0, 0.0, 700.0, 900.0)),
            Err(SnapshotError::InvalidPid)
        );
    }
}

/// Errors produced while adapting immutable snapshots to platform operations.
#[derive(Debug, PartialEq)]
pub enum WindowAdapterError<D, S> {
    Discovery(D),
    Snapshot(SnapshotError),
    WindowNotFound { window_id: u32 },
    AmbiguousWindow { window_id: u32, count: usize },
    Setter(S),
}

fn find_fresh_window<D, S>(
    windows: &[DiscoveredWindow],
    window_id: u32,
) -> Result<DiscoveredWindow, WindowAdapterError<D, S>> {
    let mut matches = windows
        .iter()
        .filter(|window| window.window_id == window_id);

    let Some(first) = matches.next() else {
        return Err(WindowAdapterError::WindowNotFound { window_id });
    };

    let result = first.clone();
    let count = 1 + matches.count();

    if count != 1 {
        return Err(WindowAdapterError::AmbiguousWindow { window_id, count });
    }

    Ok(result)
}

/// Execute snapshots using injected discovery and mutation operations.
///
/// Discovery is repeated during preflight, immediately before each apply,
/// after each successful apply, and independently before and after rollback.
/// The function itself does not call operating-system APIs.
pub fn execute_window_snapshots<D, S, Discover, SetBounds>(
    snapshots: &[WindowSnapshot],
    mut discover: Discover,
    mut set_bounds: SetBounds,
) -> Result<
    (),
    crate::window_transaction::MultiWindowTransactionError<
        WindowAdapterError<D, S>,
        WindowAdapterError<D, S>,
    >,
>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    SetBounds: FnMut(u32, &DiscoveredWindow, &WindowBounds) -> Result<(), S>,
{
    use std::cell::RefCell;

    let discover = RefCell::new(&mut discover);
    let set_bounds = RefCell::new(&mut set_bounds);

    // Record an apply attempt immediately before invoking the setter.
    // This includes setters that partially mutate and then return an error.
    let apply_attempted = RefCell::new(Vec::<u32>::new());

    crate::window_transaction::execute_multi_window_transaction(
        snapshots,
        |snapshot| snapshot.window_id,
        |snapshot| {
            let windows = (discover.borrow_mut())().map_err(WindowAdapterError::Discovery)?;
            let fresh = find_fresh_window(&windows, snapshot.window_id)?;

            snapshot
                .validate_fresh(&fresh, WindowTransactionPhase::Original)
                .map_err(WindowAdapterError::Snapshot)
        },
        |snapshot| {
            let windows = (discover.borrow_mut())().map_err(WindowAdapterError::Discovery)?;
            let fresh = find_fresh_window(&windows, snapshot.window_id)?;

            snapshot
                .validate_fresh(&fresh, WindowTransactionPhase::Original)
                .map_err(WindowAdapterError::Snapshot)?;

            // Do not issue an OS mutation for an already-satisfied snapshot.
            if !geometries_identical(&snapshot.original_bounds, &snapshot.target_bounds) {
                apply_attempted.borrow_mut().push(snapshot.window_id);

                (set_bounds.borrow_mut())(snapshot.pid, &fresh, &snapshot.target_bounds)
                    .map_err(WindowAdapterError::Setter)?;
            }

            let windows = (discover.borrow_mut())().map_err(WindowAdapterError::Discovery)?;
            let fresh = find_fresh_window(&windows, snapshot.window_id)?;

            snapshot
                .validate_fresh(&fresh, WindowTransactionPhase::Target)
                .map_err(WindowAdapterError::Snapshot)
        },
        |snapshot| {
            let windows = (discover.borrow_mut())().map_err(WindowAdapterError::Discovery)?;
            let fresh = find_fresh_window(&windows, snapshot.window_id)?;

            let phase = match snapshot.classify_fresh(&fresh) {
                Ok(phase) => phase,
                Err(SnapshotError::GeometryDoesNotMatch(_))
                    if apply_attempted.borrow().contains(&snapshot.window_id) =>
                {
                    // The setter may have changed only part of the geometry.
                    // Identity has already been validated by classify_fresh().
                    // Restore the original snapshot, then independently verify it.
                    WindowTransactionPhase::Target
                }
                Err(error) => return Err(WindowAdapterError::Snapshot(error)),
            };

            match phase {
                WindowTransactionPhase::Original => Ok(()),
                WindowTransactionPhase::Target => {
                    (set_bounds.borrow_mut())(snapshot.pid, &fresh, &snapshot.original_bounds)
                        .map_err(WindowAdapterError::Setter)?;

                    let windows =
                        (discover.borrow_mut())().map_err(WindowAdapterError::Discovery)?;
                    let fresh = find_fresh_window(&windows, snapshot.window_id)?;

                    snapshot
                        .validate_fresh(&fresh, WindowTransactionPhase::Original)
                        .map_err(WindowAdapterError::Snapshot)
                }
            }
        },
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedWindowStep {
    pub window_id: u32,
    pub pid: u32,
    pub title: String,
    pub from_bounds: WindowBounds,
    pub to_bounds: WindowBounds,
    pub has_peer_identity: bool,
    pub has_start_time: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransactionSimulationReport {
    pub transaction_ready: bool,
    pub preflight_passed: bool,
    pub apply_steps: Vec<PlannedWindowStep>,
    pub rollback_steps: Vec<PlannedWindowStep>,
    pub rollback_simulation_passed: bool,
    pub notes: Vec<String>,
}

/// Builds a read-only window transaction plan, re-verifies window & process identity
/// (PID, PID version / audit token / process start time, window ID, title, original frame),
/// and simulates multi-window rollback in memory without mutating any OS windows.
pub fn build_read_only_transaction_plan<D, Discover, ProcessCheck>(
    snapshots: &[WindowSnapshot],
    mut discover: Discover,
    mut check_process: ProcessCheck,
) -> Result<TransactionSimulationReport, WindowAdapterError<D, &'static str>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
{
    let fresh_windows = discover().map_err(WindowAdapterError::Discovery)?;
    let mut mirror_windows = Vec::with_capacity(snapshots.len());
    let mut apply_steps = Vec::with_capacity(snapshots.len());

    for snapshot in snapshots {
        let fresh = find_fresh_window(&fresh_windows, snapshot.window_id)?;
        let (actual_identity, actual_start_time) = check_process(snapshot.pid);
        snapshot
            .validate_identity_with_process(
                &fresh,
                actual_identity.as_ref(),
                actual_start_time.as_ref(),
            )
            .map_err(WindowAdapterError::Snapshot)?;
        snapshot
            .validate_fresh(&fresh, WindowTransactionPhase::Original)
            .map_err(WindowAdapterError::Snapshot)?;

        mirror_windows.push(fresh);
        apply_steps.push(PlannedWindowStep {
            window_id: snapshot.window_id,
            pid: snapshot.pid,
            title: snapshot.title.clone(),
            from_bounds: snapshot.original_bounds.clone(),
            to_bounds: snapshot.target_bounds.clone(),
            has_peer_identity: snapshot.expected_identity.is_some(),
            has_start_time: snapshot.expected_start_time.is_some(),
        });
    }

    let rollback_steps: Vec<PlannedWindowStep> = apply_steps
        .iter()
        .rev()
        .map(|step| PlannedWindowStep {
            window_id: step.window_id,
            pid: step.pid,
            title: step.title.clone(),
            from_bounds: step.to_bounds.clone(),
            to_bounds: step.from_bounds.clone(),
            has_peer_identity: step.has_peer_identity,
            has_start_time: step.has_start_time,
        })
        .collect();

    // Simulate fault-injected rollback on the in-memory mirror when >= 2 windows exist.
    let mut notes = vec![
        "transaction_ready=false: read-only plan & in-memory rollback simulation only".to_owned(),
    ];
    let rollback_simulation_passed = if snapshots.len() >= 2 {
        use std::cell::RefCell;
        let sim_state = RefCell::new(mirror_windows);
        let apply_count = RefCell::new(0usize);
        let fail_target_id = snapshots.last().map(|s| s.window_id);

        let sim_res = execute_window_snapshots::<&'static str, &'static str, _, _>(
            snapshots,
            || Ok(sim_state.borrow().clone()),
            |pid, fresh, new_bounds| {
                let mut count = apply_count.borrow_mut();
                *count += 1;
                // Inject a failure on the final forward apply to verify rollback of earlier windows.
                if Some(fresh.window_id) == fail_target_id
                    && *count <= snapshots.len()
                    && !geometries_identical(&fresh.bounds, &snapshots.last().unwrap().original_bounds)
                {
                    return Err("simulated_apply_failure");
                }
                if Some(fresh.window_id) == fail_target_id && *count == snapshots.len() {
                    return Err("simulated_apply_failure");
                }
                let mut state = sim_state.borrow_mut();
                let target = state
                    .iter_mut()
                    .find(|w| w.window_id == fresh.window_id && w.pid == pid)
                    .ok_or("missing_simulated_window")?;
                target.bounds = new_bounds.clone();
                Ok(())
            },
        );

        let restored = sim_state.borrow().iter().all(|w| {
            snapshots
                .iter()
                .find(|s| s.window_id == w.window_id)
                .is_some_and(|s| geometries_identical(&w.bounds, &s.original_bounds))
        });

        match sim_res {
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                rollback_failures,
                ..
            }) if rollback_failures.is_empty() && restored => {
                notes.push("in-memory fault-injected rollback simulation passed".to_owned());
                true
            }
            Ok(()) => {
                notes.push("in-memory simulation completed (no-op geometry)".to_owned());
                restored
            }
            _ => false,
        }
    } else {
        notes.push("single/empty snapshot set: rollback simulation skipped".to_owned());
        true
    };

    Ok(TransactionSimulationReport {
        transaction_ready: false,
        preflight_passed: true,
        apply_steps,
        rollback_steps,
        rollback_simulation_passed,
        notes,
    })
}

#[derive(Debug, PartialEq)]
pub enum SingleWindowAxError<D, S> {
    InvalidWindowCount(usize),
    Adapter(WindowAdapterError<D, S>),
    RollbackFailed {
        apply_error: WindowAdapterError<D, S>,
        rollback_error: WindowAdapterError<D, S>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SingleWindowAxReport {
    pub window_id: u32,
    pub pid: u32,
    pub transaction_ready: bool,
    pub preflight_verified: bool,
    pub applied: bool,
    pub post_apply_verified: bool,
    pub rolled_back: bool,
    pub post_rollback_verified: bool,
    pub final_bounds: WindowBounds,
}

/// Fail-closed single-window AX adapter:
/// 1. Rejects anything other than exactly 1 `WindowSnapshot`.
/// 2. Re-discovers and verifies `window_id`, `pid`, `pid_version`, `audit_token`, `start_time`,
///    `owner_name`, `title`, and `original_bounds` before mutating.
/// 3. Invokes `set_bounds` for that single window only.
/// 4. Re-discovers and verifies `target_bounds` (plus identity) after mutating.
/// 5. On post-apply failure (or if `rollback_after_verify` is true), restores `original_bounds`
///    and re-verifies the restored geometry.
pub fn execute_single_window_ax<D, S, Discover, ProcessCheck, SetBounds>(
    snapshots: &[WindowSnapshot],
    rollback_after_verify: bool,
    mut discover: Discover,
    mut check_process: ProcessCheck,
    mut set_bounds: SetBounds,
) -> Result<SingleWindowAxReport, SingleWindowAxError<D, S>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    SetBounds: FnMut(u32, &DiscoveredWindow, &WindowBounds) -> Result<(), S>,
{
    if snapshots.len() != 1 {
        return Err(SingleWindowAxError::InvalidWindowCount(snapshots.len()));
    }
    let snapshot = &snapshots[0];

    // 1 & 2. Preflight: re-discover + verify full process & window identity + original geometry.
    let windows = discover()
        .map_err(WindowAdapterError::Discovery)
        .map_err(SingleWindowAxError::Adapter)?;
    let fresh = find_fresh_window(&windows, snapshot.window_id).map_err(SingleWindowAxError::Adapter)?;
    let (actual_id, actual_st) = check_process(snapshot.pid);
    snapshot
        .validate_identity_with_process(&fresh, actual_id.as_ref(), actual_st.as_ref())
        .map_err(WindowAdapterError::Snapshot)
        .map_err(SingleWindowAxError::Adapter)?;
    snapshot
        .validate_fresh(&fresh, WindowTransactionPhase::Original)
        .map_err(WindowAdapterError::Snapshot)
        .map_err(SingleWindowAxError::Adapter)?;

    // 3. Single-window mutation (no-op if original == target).
    let is_noop = geometries_identical(&snapshot.original_bounds, &snapshot.target_bounds);
    if !is_noop {
        if let Err(err) = set_bounds(snapshot.pid, &fresh, &snapshot.target_bounds) {
            let apply_error = WindowAdapterError::Setter(err);
            // Attempt fail-safe rollback in case setter partially mutated bounds before failing.
            if let Err(rb_err) = attempt_single_rollback(
                snapshot,
                &mut discover,
                &mut check_process,
                &mut set_bounds,
            ) {
                return Err(SingleWindowAxError::RollbackFailed {
                    apply_error,
                    rollback_error: rb_err,
                });
            }
            return Err(SingleWindowAxError::Adapter(apply_error));
        }
    }

    // 4. Post-apply verification: re-discover + re-verify identity & target bounds.
    let post_windows = match discover() {
        Ok(w) => w,
        Err(err) => {
            let apply_error = WindowAdapterError::Discovery(err);
            return Err(SingleWindowAxError::Adapter(apply_error));
        }
    };
    let post_fresh = match find_fresh_window(&post_windows, snapshot.window_id) {
        Ok(w) => w,
        Err(err) => return Err(SingleWindowAxError::Adapter(err)),
    };
    let (post_id, post_st) = check_process(snapshot.pid);
    if let Err(err) = snapshot
        .validate_identity_with_process(&post_fresh, post_id.as_ref(), post_st.as_ref())
        .and_then(|()| snapshot.validate_fresh(&post_fresh, WindowTransactionPhase::Target))
    {
        let apply_error = WindowAdapterError::Snapshot(err);
        if let Err(rb_err) = attempt_single_rollback(
            snapshot,
            &mut discover,
            &mut check_process,
            &mut set_bounds,
        ) {
            return Err(SingleWindowAxError::RollbackFailed {
                apply_error,
                rollback_error: rb_err,
            });
        }
        return Err(SingleWindowAxError::Adapter(apply_error));
    }

    // 5. Optional verified rollback (for single-window reversible smoke testing).
    if rollback_after_verify && !is_noop {
        attempt_single_rollback(snapshot, &mut discover, &mut check_process, &mut set_bounds)
            .map_err(SingleWindowAxError::Adapter)?;
        return Ok(SingleWindowAxReport {
            window_id: snapshot.window_id,
            pid: snapshot.pid,
            transaction_ready: false,
            preflight_verified: true,
            applied: true,
            post_apply_verified: true,
            rolled_back: true,
            post_rollback_verified: true,
            final_bounds: snapshot.original_bounds.clone(),
        });
    }

    Ok(SingleWindowAxReport {
        window_id: snapshot.window_id,
        pid: snapshot.pid,
        transaction_ready: false,
        preflight_verified: true,
        applied: !is_noop,
        post_apply_verified: true,
        rolled_back: false,
        post_rollback_verified: false,
        final_bounds: post_fresh.bounds,
    })
}

fn attempt_single_rollback<D, S, Discover, ProcessCheck, SetBounds>(
    snapshot: &WindowSnapshot,
    discover: &mut Discover,
    check_process: &mut ProcessCheck,
    set_bounds: &mut SetBounds,
) -> Result<(), WindowAdapterError<D, S>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    SetBounds: FnMut(u32, &DiscoveredWindow, &WindowBounds) -> Result<(), S>,
{
    let windows = discover().map_err(WindowAdapterError::Discovery)?;
    let fresh = find_fresh_window(&windows, snapshot.window_id)?;
    let (actual_id, actual_st) = check_process(snapshot.pid);
    snapshot
        .validate_identity_with_process(&fresh, actual_id.as_ref(), actual_st.as_ref())
        .map_err(WindowAdapterError::Snapshot)?;

    match snapshot.classify_fresh(&fresh) {
        Ok(WindowTransactionPhase::Original) => return Ok(()),
        Ok(WindowTransactionPhase::Target)
        | Err(SnapshotError::GeometryDoesNotMatch(_)) => {}
        Err(err) => return Err(WindowAdapterError::Snapshot(err)),
    }

    set_bounds(snapshot.pid, &fresh, &snapshot.original_bounds)
        .map_err(WindowAdapterError::Setter)?;

    let after_windows = discover().map_err(WindowAdapterError::Discovery)?;
    let after_fresh = find_fresh_window(&after_windows, snapshot.window_id)?;
    let (after_id, after_st) = check_process(snapshot.pid);
    snapshot
        .validate_identity_with_process(&after_fresh, after_id.as_ref(), after_st.as_ref())
        .map_err(WindowAdapterError::Snapshot)?;
    snapshot
        .validate_fresh(&after_fresh, WindowTransactionPhase::Original)
        .map_err(WindowAdapterError::Snapshot)?;

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeometryStabilityConfig {
    pub required_consecutive: usize,
    pub sample_interval: std::time::Duration,
    pub timeout: std::time::Duration,
    pub tolerance: f64,
}

impl Default for GeometryStabilityConfig {
    fn default() -> Self {
        Self {
            required_consecutive: 5,
            sample_interval: std::time::Duration::from_millis(200),
            timeout: std::time::Duration::from_secs(5),
            tolerance: GEOMETRY_TOLERANCE,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GeometryStabilityError<D> {
    InvalidConfig,
    Discovery(D),
    WindowNotFound { window_id: u32 },
    AmbiguousWindow { window_id: u32, count: usize },
    IdentityChanged(&'static str),
    Timeout {
        window_id: u32,
        samples_taken: usize,
        max_consecutive: usize,
        last_bounds: WindowBounds,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeometryStabilityReport {
    pub window_id: u32,
    pub pid: u32,
    pub samples_taken: usize,
    pub consecutive_stable: usize,
    pub stable_window: DiscoveredWindow,
}

fn bounds_within_tolerance(left: &WindowBounds, right: &WindowBounds, tolerance: f64) -> bool {
    (left.x - right.x).abs() <= tolerance
        && (left.y - right.y).abs() <= tolerance
        && (left.width - right.width).abs() <= tolerance
        && (left.height - right.height).abs() <= tolerance
}

fn find_stability_window<D>(
    windows: &[DiscoveredWindow],
    window_id: u32,
) -> Result<DiscoveredWindow, GeometryStabilityError<D>> {
    let mut matches = windows.iter().filter(|w| w.window_id == window_id);
    let Some(first) = matches.next() else {
        return Err(GeometryStabilityError::WindowNotFound { window_id });
    };
    let count = 1 + matches.count();
    if count != 1 {
        return Err(GeometryStabilityError::AmbiguousWindow { window_id, count });
    }
    Ok(first.clone())
}

pub fn wait_for_stable_window_geometry<D, Discover, ProcessCheck>(
    window_id: u32,
    config: GeometryStabilityConfig,
    discover: Discover,
    check_process: ProcessCheck,
) -> Result<GeometryStabilityReport, GeometryStabilityError<D>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
{
    wait_for_stable_window_geometry_with_sleep(
        window_id,
        config,
        discover,
        check_process,
        std::thread::sleep,
    )
}

pub fn wait_for_stable_window_geometry_with_sleep<D, Discover, ProcessCheck, Sleep>(
    window_id: u32,
    config: GeometryStabilityConfig,
    mut discover: Discover,
    mut check_process: ProcessCheck,
    mut sleep_fn: Sleep,
) -> Result<GeometryStabilityReport, GeometryStabilityError<D>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    Sleep: FnMut(std::time::Duration),
{
    if config.required_consecutive == 0
        || !config.tolerance.is_finite()
        || config.tolerance < 0.0
    {
        return Err(GeometryStabilityError::InvalidConfig);
    }

    let start = std::time::Instant::now();
    let deadline = start + config.timeout;

    let initial_windows = discover().map_err(GeometryStabilityError::Discovery)?;
    let baseline = find_stability_window(&initial_windows, window_id)?;
    let (baseline_id, baseline_st) = check_process(baseline.pid);

    let mut anchor_bounds = baseline.bounds.clone();
    let mut latest_window = baseline.clone();
    let mut samples_taken: usize = 1;
    let mut consecutive_stable: usize = 1;
    let mut max_consecutive: usize = 1;

    while consecutive_stable < config.required_consecutive {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(GeometryStabilityError::Timeout {
                window_id,
                samples_taken,
                max_consecutive,
                last_bounds: latest_window.bounds,
            });
        }

        let remaining = deadline.saturating_duration_since(now);
        sleep_fn(config.sample_interval.min(remaining));

        let windows = discover().map_err(GeometryStabilityError::Discovery)?;
        let fresh = find_stability_window(&windows, window_id)?;
        let (fresh_id, fresh_st) = check_process(fresh.pid);

        if fresh.pid != baseline.pid {
            return Err(GeometryStabilityError::IdentityChanged("PID"));
        }
        if fresh.owner_name != baseline.owner_name {
            return Err(GeometryStabilityError::IdentityChanged("owner"));
        }
        if fresh.title != baseline.title {
            return Err(GeometryStabilityError::IdentityChanged("title"));
        }
        if baseline_id.is_some() && fresh_id != baseline_id {
            return Err(GeometryStabilityError::IdentityChanged(
                "peer audit_token/pid_version",
            ));
        }
        if baseline_st.is_some() && fresh_st != baseline_st {
            return Err(GeometryStabilityError::IdentityChanged(
                "process start_time",
            ));
        }

        samples_taken += 1;
        if bounds_within_tolerance(&fresh.bounds, &anchor_bounds, config.tolerance) {
            consecutive_stable += 1;
            max_consecutive = max_consecutive.max(consecutive_stable);
        } else {
            consecutive_stable = 1;
            anchor_bounds = fresh.bounds.clone();
        }
        latest_window = fresh;
    }

    Ok(GeometryStabilityReport {
        window_id,
        pid: latest_window.pid,
        samples_taken,
        consecutive_stable,
        stable_window: latest_window,
    })
}

#[cfg(test)]
mod execution_tests {
    use super::*;
    use std::cell::RefCell;

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> WindowBounds {
        WindowBounds {
            x,
            y,
            width,
            height,
        }
    }

    fn window(id: u32) -> DiscoveredWindow {
        DiscoveredWindow {
            window_id: id,
            pid: 456 + id,
            owner_name: Some("Minecraft".to_owned()),
            title: Some(format!("Minecraft {id}")),
            bounds: bounds(100.0, 80.0, 800.0, 600.0),
        }
    }

    fn snapshot(id: u32) -> WindowSnapshot {
        WindowSnapshot::new(&window(id), bounds(0.0, 24.0, 700.0, 900.0)).unwrap()
    }

    #[test]
    fn executes_multiple_windows_and_verifies_target_geometry() {
        let state = RefCell::new(vec![window(1), window(2)]);
        let snapshots = vec![snapshot(1), snapshot(2)];

        let result = execute_window_snapshots(
            &snapshots,
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_, fresh, desired| {
                let mut state = state.borrow_mut();
                let current = state
                    .iter_mut()
                    .find(|item| item.window_id == fresh.window_id)
                    .unwrap();
                current.bounds = desired.clone();
                Ok::<_, &'static str>(())
            },
        );

        assert_eq!(result, Ok(()));

        let state = state.borrow();
        assert!(snapshots.iter().all(|snapshot| {
            let current = state
                .iter()
                .find(|item| item.window_id == snapshot.window_id)
                .unwrap();
            snapshot
                .validate_fresh(current, WindowTransactionPhase::Target)
                .is_ok()
        }));
    }

    #[test]
    fn preflight_failure_prevents_all_setter_calls() {
        let mut changed = window(2);
        changed.title = Some("Unexpected title".to_owned());

        let state = RefCell::new(vec![window(1), changed]);
        let setter_calls = RefCell::new(0usize);
        let snapshots = vec![snapshot(1), snapshot(2)];

        let result = execute_window_snapshots(
            &snapshots,
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_, _, _| {
                *setter_calls.borrow_mut() += 1;
                Ok::<_, &'static str>(())
            },
        );

        assert!(matches!(
            result,
            Err(
                crate::window_transaction::MultiWindowTransactionError::PreflightFailed {
                    window_id: 2,
                    source: WindowAdapterError::Snapshot(SnapshotError::IdentityChanged("title")),
                }
            )
        ));
        assert_eq!(*setter_calls.borrow(), 0);
    }

    #[test]
    fn detects_successful_setter_that_did_not_apply_geometry() {
        let state = RefCell::new(vec![window(1)]);
        let snapshots = vec![snapshot(1)];

        let result = execute_window_snapshots(
            &snapshots,
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_, _, _| Ok::<_, &'static str>(()),
        );

        assert!(matches!(
            result,
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                window_id: 1,
                source: WindowAdapterError::Snapshot(
                    SnapshotError::GeometryDoesNotMatch(WindowTransactionPhase::Target)
                ),
                rollback_failures,
            }) if rollback_failures.is_empty()
        ));

        assert_eq!(state.borrow()[0].bounds, snapshots[0].original_bounds);
    }

    #[test]
    fn partially_applied_failure_rolls_back_in_reverse_order_and_verifies() {
        let state = RefCell::new(vec![window(1), window(2)]);
        let snapshots = vec![snapshot(1), snapshot(2)];
        let setter_calls = RefCell::new(Vec::<(u32, f64)>::new());

        let result = execute_window_snapshots(
            &snapshots,
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_, fresh, desired| {
                setter_calls.borrow_mut().push((fresh.window_id, desired.x));

                let mut state = state.borrow_mut();
                let current = state
                    .iter_mut()
                    .find(|item| item.window_id == fresh.window_id)
                    .unwrap();

                // Simulate a setter that changes geometry but reports failure
                // for the second window during its apply phase.
                current.bounds = desired.clone();

                if fresh.window_id == 2 && desired.x == 0.0 {
                    return Err("simulated partial setter failure");
                }

                Ok(())
            },
        );

        assert!(matches!(
            result,
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                window_id: 2,
                source: WindowAdapterError::Setter("simulated partial setter failure"),
                rollback_failures,
            }) if rollback_failures.is_empty()
        ));

        assert_eq!(
            *setter_calls.borrow(),
            vec![(1, 0.0), (2, 0.0), (2, 100.0), (1, 100.0)]
        );

        let state = state.borrow();
        for snapshot in &snapshots {
            let current = state
                .iter()
                .find(|item| item.window_id == snapshot.window_id)
                .unwrap();
            assert!(
                snapshot
                    .validate_fresh(current, WindowTransactionPhase::Original)
                    .is_ok()
            );
        }
    }

    #[test]
    fn rejects_ambiguous_window_id_during_preflight() {
        let duplicate = window(1);
        let state = vec![duplicate.clone(), duplicate];
        let setter_calls = RefCell::new(0usize);

        let result = execute_window_snapshots(
            &[snapshot(1)],
            || Ok::<_, &'static str>(state.clone()),
            |_, _, _| {
                *setter_calls.borrow_mut() += 1;
                Ok::<_, &'static str>(())
            },
        );

        assert!(matches!(
            result,
            Err(
                crate::window_transaction::MultiWindowTransactionError::PreflightFailed {
                    window_id: 1,
                    source: WindowAdapterError::AmbiguousWindow {
                        window_id: 1,
                        count: 2,
                    },
                }
            )
        ));
        assert_eq!(*setter_calls.borrow(), 0);
    }

    #[test]
    fn missing_window_during_apply_is_reported_as_rollback_failure_if_still_missing() {
        use std::cell::Cell;

        let discovery_calls = Cell::new(0usize);

        let result = execute_window_snapshots(
            &[snapshot(1)],
            || {
                let call = discovery_calls.get() + 1;
                discovery_calls.set(call);

                match call {
                    1 => Ok::<_, &'static str>(vec![window(1)]),
                    2 | 3 => Ok(Vec::new()),
                    _ => unreachable!(),
                }
            },
            |_, _, _| Ok::<_, &'static str>(()),
        );

        assert!(matches!(
            result,
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                window_id: 1,
                source: WindowAdapterError::WindowNotFound { window_id: 1 },
                rollback_failures,
            }) if rollback_failures.len() == 1
                && rollback_failures[0].window_id == 1
                && rollback_failures[0].source
                    == WindowAdapterError::WindowNotFound { window_id: 1 }
        ));

        assert_eq!(discovery_calls.get(), 3);
    }

    #[test]
    fn identity_change_during_apply_prevents_mutation_and_rollback() {
        use std::cell::Cell;

        let discovery_calls = Cell::new(0usize);

        let result = execute_window_snapshots::<&str, &str, _, _>(
            &[snapshot(1)],
            || {
                let call = discovery_calls.get() + 1;
                discovery_calls.set(call);

                let mut current = window(1);
                if call >= 2 {
                    current.title = Some("Replaced window".to_owned());
                }

                Ok::<_, &'static str>(vec![current])
            },
            |_, _, _| panic!("setter must not run after identity validation fails"),
        );

        assert!(matches!(
            result,
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                window_id: 1,
                source: WindowAdapterError::Snapshot(
                    SnapshotError::IdentityChanged("title")
                ),
                rollback_failures,
            }) if rollback_failures.len() == 1
                && rollback_failures[0].source
                    == WindowAdapterError::Snapshot(
                        SnapshotError::IdentityChanged("title")
                    )
        ));

        assert_eq!(discovery_calls.get(), 3);
    }

    #[test]
    fn rollback_failure_is_reported_and_does_not_stop_prior_recovery() {
        let state = RefCell::new(vec![window(1), window(2)]);
        let snapshots = vec![snapshot(1), snapshot(2)];
        let setter_calls = RefCell::new(Vec::<(u32, f64)>::new());

        let result = execute_window_snapshots(
            &snapshots,
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_, fresh, desired| {
                setter_calls.borrow_mut().push((fresh.window_id, desired.x));

                if fresh.window_id == 2 && desired.x == 100.0 {
                    return Err("rollback failure");
                }

                let mut state = state.borrow_mut();
                let current = state
                    .iter_mut()
                    .find(|item| item.window_id == fresh.window_id)
                    .unwrap();

                current.bounds = desired.clone();

                if fresh.window_id == 2 && desired.x == 0.0 {
                    return Err("apply failure");
                }

                Ok(())
            },
        );

        assert!(matches!(
            result,
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                window_id: 2,
                source: WindowAdapterError::Setter("apply failure"),
                rollback_failures,
            }) if rollback_failures.len() == 1
                && rollback_failures[0].window_id == 2
                && rollback_failures[0].source
                    == WindowAdapterError::Setter("rollback failure")
        ));

        assert_eq!(
            *setter_calls.borrow(),
            vec![(1, 0.0), (2, 0.0), (2, 100.0), (1, 100.0)]
        );

        let state = state.borrow();
        assert_eq!(state[0].bounds, snapshots[0].original_bounds);
        assert_eq!(state[1].bounds, snapshots[1].target_bounds);
    }

    #[test]
    fn validate_target_accepts_identical_original_geometry() {
        let original = window(1);
        let snapshot = WindowSnapshot::new(&original, original.bounds.clone()).unwrap();

        assert_eq!(
            snapshot.validate_fresh(&original, WindowTransactionPhase::Target),
            Ok(())
        );
    }

    #[test]
    fn executes_noop_snapshot_without_setter_call() {
        let original = window(1);
        let state = RefCell::new(vec![original.clone()]);
        let noop = WindowSnapshot::new(&original, original.bounds.clone()).unwrap();
        let setter_calls = RefCell::new(0usize);

        let result = execute_window_snapshots(
            &[noop],
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_, _, _| {
                *setter_calls.borrow_mut() += 1;
                Ok::<_, &'static str>(())
            },
        );

        assert_eq!(result, Ok(()));
        assert_eq!(*setter_calls.borrow(), 0);
        assert_eq!(state.borrow()[0].bounds, original.bounds);
    }

    #[test]
    fn partially_mutated_setter_failure_restores_original_geometry() {
        let state = RefCell::new(vec![window(1)]);
        let snapshots = vec![snapshot(1)];
        let setter_calls = RefCell::new(Vec::<(u32, f64)>::new());

        let result = execute_window_snapshots(
            &snapshots,
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_, fresh, desired| {
                setter_calls.borrow_mut().push((fresh.window_id, desired.x));

                let mut state = state.borrow_mut();
                let current = state
                    .iter_mut()
                    .find(|item| item.window_id == fresh.window_id)
                    .unwrap();

                if desired.x == 0.0 {
                    // Simulate a partial position/size update before failure.
                    current.bounds = bounds(50.0, 40.0, 750.0, 700.0);
                    return Err("partial setter failure");
                }

                current.bounds = desired.clone();
                Ok(())
            },
        );

        assert!(matches!(
            result,
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                window_id: 1,
                source: WindowAdapterError::Setter("partial setter failure"),
                rollback_failures,
            }) if rollback_failures.is_empty()
        ));

        assert_eq!(*setter_calls.borrow(), vec![(1, 0.0), (1, 100.0)]);
        assert_eq!(state.borrow()[0].bounds, snapshots[0].original_bounds);
    }

    #[test]
    fn post_apply_discovery_failure_still_restores_original_geometry() {
        use std::cell::Cell;

        let state = RefCell::new(vec![window(1)]);
        let discovery_calls = Cell::new(0usize);
        let setter_calls = RefCell::new(Vec::<(u32, f64)>::new());

        let result = execute_window_snapshots(
            &[snapshot(1)],
            || {
                let call = discovery_calls.get() + 1;
                discovery_calls.set(call);

                if call == 3 {
                    return Err("post-apply discovery failure");
                }

                Ok::<_, &'static str>(state.borrow().clone())
            },
            |_, fresh, desired| {
                setter_calls.borrow_mut().push((fresh.window_id, desired.x));

                let mut state = state.borrow_mut();
                let current = state
                    .iter_mut()
                    .find(|item| item.window_id == fresh.window_id)
                    .unwrap();

                if desired.x == 0.0 {
                    // Apply leaves an intermediate geometry, then succeeds.
                    current.bounds = bounds(50.0, 40.0, 750.0, 700.0);
                } else {
                    current.bounds = desired.clone();
                }

                Ok::<_, &'static str>(())
            },
        );

        assert!(matches!(
            result,
            Err(crate::window_transaction::MultiWindowTransactionError::ApplyFailed {
                window_id: 1,
                source: WindowAdapterError::Discovery("post-apply discovery failure"),
                rollback_failures,
            }) if rollback_failures.is_empty()
        ));

        assert_eq!(discovery_calls.get(), 5);
        assert_eq!(*setter_calls.borrow(), vec![(1, 0.0), (1, 100.0)]);
        assert_eq!(state.borrow()[0].bounds, snapshot(1).original_bounds);
    }

    #[test]
    fn discovery_failure_preserves_its_own_error_type() {
        let result = execute_window_snapshots::<&str, u8, _, _>(
            &[snapshot(1)],
            || Err("discovery failed"),
            |_, _, _| Ok(()),
        );

        assert!(matches!(
            result,
            Err(
                crate::window_transaction::MultiWindowTransactionError::PreflightFailed {
                    window_id: 1,
                    source: WindowAdapterError::Discovery("discovery failed"),
                }
            )
        ));
    }

    #[test]
    fn discovery_and_setter_may_use_different_error_types() {
        let result = execute_window_snapshots::<&str, u8, _, _>(
            &[],
            || Ok::<_, &str>(Vec::new()),
            |_, _, _| Ok::<_, u8>(()),
        );

        assert_eq!(result, Ok(()));
    }

    #[test]
    fn read_only_transaction_plan_verifies_identity_and_simulates_rollback() {
        let id1 = PeerIdentity {
            pid: 457,
            pid_version: 7,
            audit_token: [457, 7, 0, 0, 0, 0, 0, 0],
        };
        let id2 = PeerIdentity {
            pid: 458,
            pid_version: 9,
            audit_token: [458, 9, 0, 0, 0, 0, 0, 0],
        };
        let st1 = ProcessStartTime {
            seconds: 1700000001,
            microseconds: 123,
        };
        let st2 = ProcessStartTime {
            seconds: 1700000002,
            microseconds: 456,
        };

        let s1 = snapshot(1).with_peer_identity(id1.clone()).with_start_time(st1.clone());
        let s2 = snapshot(2).with_peer_identity(id2.clone()).with_start_time(st2.clone());
        let w1 = DiscoveredWindow {
            window_id: s1.window_id,
            pid: s1.pid,
            owner_name: s1.owner_name.clone(),
            title: Some(s1.title.clone()),
            bounds: s1.original_bounds.clone(),
        };
        let w2 = DiscoveredWindow {
            window_id: s2.window_id,
            pid: s2.pid,
            owner_name: s2.owner_name.clone(),
            title: Some(s2.title.clone()),
            bounds: s2.original_bounds.clone(),
        };

        let report = build_read_only_transaction_plan(
            &[s1.clone(), s2.clone()],
            || Ok::<_, &'static str>(vec![w1.clone(), w2.clone()]),
            |pid| match pid {
                457 => (Some(id1.clone()), Some(st1.clone())),
                458 => (Some(id2.clone()), Some(st2.clone())),
                _ => (None, None),
            },
        )
        .expect("read-only transaction plan must succeed");

        assert!(!report.transaction_ready);
        assert!(report.preflight_passed);
        assert!(report.rollback_simulation_passed);
        assert_eq!(report.apply_steps.len(), 2);
        assert_eq!(report.rollback_steps.len(), 2);
        assert_eq!(report.rollback_steps[0].window_id, 2);
        assert_eq!(report.rollback_steps[1].window_id, 1);

        // Audit token / pid_version mismatch must fail preflight.
        let bad_id1 = PeerIdentity {
            pid: 457,
            pid_version: 8,
            audit_token: [457, 8, 0, 0, 0, 0, 0, 0],
        };
        let err = build_read_only_transaction_plan(
            &[s1.clone(), s2.clone()],
            || Ok::<_, &'static str>(vec![w1.clone(), w2.clone()]),
            |pid| match pid {
                457 => (Some(bad_id1.clone()), Some(st1.clone())),
                458 => (Some(id2.clone()), Some(st2.clone())),
                _ => (None, None),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            WindowAdapterError::Snapshot(SnapshotError::IdentityChanged(
                "peer audit_token/pid_version"
            ))
        );

        // Process start_time mismatch (PID reuse) must fail preflight.
        let reused_st1 = ProcessStartTime {
            seconds: 1700000999,
            microseconds: 123,
        };
        let err = build_read_only_transaction_plan(
            &[s1, s2],
            || Ok::<_, &'static str>(vec![w1.clone(), w2.clone()]),
            |pid| match pid {
                457 => (Some(id1.clone()), Some(reused_st1.clone())),
                458 => (Some(id2.clone()), Some(st2.clone())),
                _ => (None, None),
            },
        )
        .unwrap_err();
        assert_eq!(
            err,
            WindowAdapterError::Snapshot(SnapshotError::IdentityChanged(
                "process start_time"
            ))
        );
    }

    #[test]
    fn single_window_ax_rejects_multi_or_empty_snapshots() {
        let res_empty = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[],
            false,
            || Ok(Vec::new()),
            |_| (None, None),
            |_, _, _| Ok(()),
        );
        assert_eq!(res_empty, Err(SingleWindowAxError::InvalidWindowCount(0)));

        let res_two = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[snapshot(1), snapshot(2)],
            false,
            || Ok(Vec::new()),
            |_| (None, None),
            |_, _, _| Ok(()),
        );
        assert_eq!(res_two, Err(SingleWindowAxError::InvalidWindowCount(2)));
    }

    #[test]
    fn single_window_ax_applies_verifies_and_rolls_back_leaving_other_window_untouched() {
        let s1 = snapshot(1);
        let s2 = snapshot(2);
        let w1 = window(1);
        let w2 = window(2);
        let state = RefCell::new(vec![w1.clone(), w2.clone()]);

        let report = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[s1.clone()],
            true,
            || Ok(state.borrow().clone()),
            |_| (None, None),
            |pid, fresh, new_bounds| {
                let mut guard = state.borrow_mut();
                let entry = guard
                    .iter_mut()
                    .find(|w| w.window_id == fresh.window_id && w.pid == pid)
                    .ok_or("missing")?;
                entry.bounds = new_bounds.clone();
                Ok(())
            },
        )
        .expect("single-window reversible apply must succeed");

        assert!(!report.transaction_ready);
        assert!(report.preflight_verified);
        assert!(report.applied);
        assert!(report.post_apply_verified);
        assert!(report.rolled_back);
        assert!(report.post_rollback_verified);
        assert_eq!(report.final_bounds, s1.original_bounds);
        // Both windows end at their original bounds; w2 was never touched.
        assert_eq!(state.borrow()[0].bounds, s1.original_bounds);
        assert_eq!(state.borrow()[1].bounds, s2.original_bounds);
    }

    #[test]
    fn single_window_ax_fault_injection_covers_ax_denied_missing_pid_reuse_drift_and_rollback_fail() {
        let st = ProcessStartTime {
            seconds: 1700000100,
            microseconds: 10,
        };
        let s1 = snapshot(1).with_start_time(st.clone());
        let w1 = window(1);

        // 1. AX denied (e.g. WindowMutationDisabled / PermissionDenied)
        let err_ax = execute_single_window_ax(
            &[s1.clone()],
            false,
            || Ok::<_, &'static str>(vec![w1.clone()]),
            |_| (None, Some(st.clone())),
            |_, _, _| Err(crate::window_accessibility::AccessibilityError::WindowMutationDisabled),
        )
        .unwrap_err();
        assert_eq!(
            err_ax,
            SingleWindowAxError::Adapter(WindowAdapterError::Setter(
                crate::window_accessibility::AccessibilityError::WindowMutationDisabled
            ))
        );

        // 2. Window disappeared
        let err_missing = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[s1.clone()],
            false,
            || Ok(Vec::new()),
            |_| (None, Some(st.clone())),
            |_, _, _| Ok(()),
        )
        .unwrap_err();
        assert_eq!(
            err_missing,
            SingleWindowAxError::Adapter(WindowAdapterError::WindowNotFound { window_id: 1 })
        );

        // 3. PID reuse (start_time mismatch)
        let err_pid_reuse = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[s1.clone()],
            false,
            || Ok(vec![w1.clone()]),
            |_| {
                (
                    None,
                    Some(ProcessStartTime {
                        seconds: 1700000999,
                        microseconds: 10,
                    }),
                )
            },
            |_, _, _| Ok(()),
        )
        .unwrap_err();
        assert_eq!(
            err_pid_reuse,
            SingleWindowAxError::Adapter(WindowAdapterError::Snapshot(
                SnapshotError::IdentityChanged("process start_time")
            ))
        );

        // 4. Geometry drift before apply
        let mut drifted = w1.clone();
        drifted.bounds.x += 50.0;
        let err_drift = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[s1.clone()],
            false,
            || Ok(vec![drifted.clone()]),
            |_| (None, Some(st.clone())),
            |_, _, _| Ok(()),
        )
        .unwrap_err();
        assert_eq!(
            err_drift,
            SingleWindowAxError::Adapter(WindowAdapterError::Snapshot(
                SnapshotError::GeometryDoesNotMatch(WindowTransactionPhase::Original)
            ))
        );

        // 5. Post-apply verification fails (setter only moved partially) -> auto-rollback succeeds
        let state_partial = RefCell::new(vec![w1.clone()]);
        let err_post = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[s1.clone()],
            false,
            || Ok(state_partial.borrow().clone()),
            |_| (None, Some(st.clone())),
            |_, _, new_bounds| {
                if geometries_identical(new_bounds, &s1.target_bounds) {
                    // Simulate partial/wrong move on forward apply
                    state_partial.borrow_mut()[0].bounds = bounds(500.0, 500.0, 700.0, 900.0);
                } else {
                    state_partial.borrow_mut()[0].bounds = new_bounds.clone();
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert!(matches!(
            err_post,
            SingleWindowAxError::Adapter(WindowAdapterError::Snapshot(
                SnapshotError::GeometryDoesNotMatch(_)
            ))
        ));
        assert_eq!(state_partial.borrow()[0].bounds, s1.original_bounds);

        // 6. Rollback failure is surfaced explicitly when a partial mutation occurred
        let state_rb_fail = RefCell::new(vec![w1.clone()]);
        let err_rb_fail = execute_single_window_ax::<&'static str, &'static str, _, _, _>(
            &[s1],
            false,
            || Ok(state_rb_fail.borrow().clone()),
            |_| (None, Some(st.clone())),
            |_, _, new_bounds| {
                if geometries_identical(new_bounds, &snapshot(1).target_bounds) {
                    state_rb_fail.borrow_mut()[0].bounds = bounds(500.0, 500.0, 700.0, 900.0);
                    Err("forward_partial_fail")
                } else {
                    Err("rollback_failed")
                }
            },
        )
        .unwrap_err();
        assert_eq!(
            err_rb_fail,
            SingleWindowAxError::RollbackFailed {
                apply_error: WindowAdapterError::Setter("forward_partial_fail"),
                rollback_error: WindowAdapterError::Setter("rollback_failed"),
            }
        );
    }

    #[test]
    fn stability_check_resets_on_resize_jump_and_passes_after_five_consecutive_samples() {
        let mut w_normal = window(1);
        w_normal.bounds = bounds(0.0, 464.0, 735.0, 432.0);
        let mut w_small = window(1);
        w_small.bounds = bounds(16.0, 678.0, 282.0, 166.0);

        // Sequence: normal -> small (resets) -> normal (resets) -> normal x4 (5 consecutive total)
        let seq = vec![
            w_normal.clone(),
            w_small,
            w_normal.clone(),
            w_normal.clone(),
            w_normal.clone(),
            w_normal.clone(),
            w_normal.clone(),
        ];
        let idx = RefCell::new(0usize);
        let cfg = GeometryStabilityConfig {
            required_consecutive: 5,
            sample_interval: std::time::Duration::from_millis(1),
            timeout: std::time::Duration::from_secs(2),
            tolerance: 2.0,
        };

        let report = wait_for_stable_window_geometry_with_sleep(
            1,
            cfg,
            || {
                let mut i = idx.borrow_mut();
                let item = seq[*i].clone();
                *i += 1;
                Ok::<_, &'static str>(vec![item])
            },
            |_| (None, None),
            |_| {},
        )
        .expect("must succeed once 5 consecutive samples stabilize");

        assert_eq!(report.window_id, 1);
        assert_eq!(report.samples_taken, 7);
        assert_eq!(report.consecutive_stable, 5);
        assert_eq!(report.stable_window.bounds, w_normal.bounds);
    }

    #[test]
    fn stability_check_times_out_when_geometry_keeps_oscillating() {
        let mut w_a = window(1);
        w_a.bounds = bounds(0.0, 464.0, 735.0, 432.0);
        let mut w_b = window(1);
        w_b.bounds = bounds(16.0, 678.0, 282.0, 166.0);

        let toggle = RefCell::new(0usize);
        let cfg = GeometryStabilityConfig {
            required_consecutive: 5,
            sample_interval: std::time::Duration::from_millis(5),
            timeout: std::time::Duration::from_millis(30),
            tolerance: 2.0,
        };

        let err = wait_for_stable_window_geometry_with_sleep(
            1,
            cfg,
            || {
                let mut t = toggle.borrow_mut();
                *t += 1;
                Ok::<_, &'static str>(vec![if *t % 2 == 0 {
                    w_a.clone()
                } else {
                    w_b.clone()
                }])
            },
            |_| (None, None),
            std::thread::sleep,
        )
        .unwrap_err();

        assert!(matches!(
            err,
            GeometryStabilityError::Timeout {
                window_id: 1,
                max_consecutive: 1,
                ..
            }
        ));
    }
}

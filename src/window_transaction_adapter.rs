//! Immutable window snapshots and phase-aware identity validation.
//!
//! This module is pure logic. It does not call CoreGraphics or Accessibility
//! APIs and does not perform window mutations.

use crate::display_geometry::DisplayGeometry;
use crate::window_discovery::{DiscoveredWindow, WindowBounds};
use crate::window_dry_run::WindowDryRunReport;
use crate::window_layout::{self, LayoutConstraints, LayoutDirection, LayoutError};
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
#[derive(Debug, Clone, PartialEq)]
pub enum WindowAdapterError<D, S> {
    Discovery(D),
    Snapshot(SnapshotError),
    Settle(WindowSettleError<D>),
    WindowNotFound { window_id: u32 },
    AmbiguousWindow { window_id: u32, count: usize },
    Setter(S),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowSettleConfig {
    pub poll_interval: std::time::Duration,
    pub timeout: std::time::Duration,
    pub tolerance: f64,
    pub consecutive_matching: usize,
}

impl Default for WindowSettleConfig {
    fn default() -> Self {
        Self {
            poll_interval: std::time::Duration::from_millis(25),
            timeout: std::time::Duration::from_millis(500),
            tolerance: GEOMETRY_TOLERANCE,
            consecutive_matching: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowSettleDiagnostic {
    pub expected: WindowBounds,
    pub actual: Option<WindowBounds>,
    pub original: WindowBounds,
    pub elapsed_ms: u64,
    pub samples: usize,
    pub identity_verified: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowSettleReport {
    pub window: DiscoveredWindow,
    pub elapsed_ms: u64,
    pub samples: usize,
    pub identity_verified: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WindowSettleError<D> {
    InvalidConfig,
    Discovery(D),
    AmbiguousWindow {
        window_id: u32,
        count: usize,
        elapsed_ms: u64,
        samples: usize,
    },
    WindowServerSettleTimeout(WindowSettleDiagnostic),
    UnexpectedSettledGeometry(WindowSettleDiagnostic),
    WindowIdentityChanged {
        reason: &'static str,
        diagnostic: WindowSettleDiagnostic,
    },
    WindowDisappeared(WindowSettleDiagnostic),
    WindowServerGeometryUnstable(WindowSettleDiagnostic),
}

pub fn wait_for_window_geometry_settle<D, Discover, ProcessCheck>(
    snapshot: &WindowSnapshot,
    expected_bounds: &WindowBounds,
    config: WindowSettleConfig,
    discover: Discover,
    check_process: ProcessCheck,
) -> Result<WindowSettleReport, WindowSettleError<D>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
{
    wait_for_window_geometry_settle_with_clock(
        snapshot,
        expected_bounds,
        config,
        discover,
        check_process,
        std::time::Instant::now,
        std::thread::sleep,
    )
}

pub fn wait_for_window_geometry_settle_with_clock<D, Discover, ProcessCheck, Now, Sleep>(
    snapshot: &WindowSnapshot,
    expected_bounds: &WindowBounds,
    config: WindowSettleConfig,
    mut discover: Discover,
    mut check_process: ProcessCheck,
    mut now_fn: Now,
    mut sleep_fn: Sleep,
) -> Result<WindowSettleReport, WindowSettleError<D>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    Now: FnMut() -> std::time::Instant,
    Sleep: FnMut(std::time::Duration),
{
    if config.consecutive_matching == 0
        || !config.tolerance.is_finite()
        || config.tolerance < 0.0
    {
        return Err(WindowSettleError::InvalidConfig);
    }

    let start = now_fn();
    let deadline = start + config.timeout;
    let mut samples = 0usize;
    let mut consecutive_expected = 0usize;
    let mut consecutive_same = 0usize;
    let mut prev_bounds: Option<WindowBounds> = None;
    let mut saw_change_between_samples = false;

    loop {
        if samples > 0 && now_fn() >= deadline {
            break;
        }

        samples += 1;
        let windows = discover().map_err(WindowSettleError::Discovery)?;
        let elapsed = now_fn().saturating_duration_since(start);
        let elapsed_ms = elapsed.as_millis() as u64;

        let fresh = match find_fresh_window::<D, &'static str>(&windows, snapshot.window_id) {
            Ok(w) => w,
            Err(WindowAdapterError::WindowNotFound { .. }) => {
                return Err(WindowSettleError::WindowDisappeared(
                    WindowSettleDiagnostic {
                        expected: expected_bounds.clone(),
                        actual: prev_bounds,
                        original: snapshot.original_bounds.clone(),
                        elapsed_ms,
                        samples,
                        identity_verified: false,
                    },
                ));
            }
            Err(WindowAdapterError::AmbiguousWindow { window_id, count }) => {
                return Err(WindowSettleError::AmbiguousWindow {
                    window_id,
                    count,
                    elapsed_ms,
                    samples,
                });
            }
            Err(_) => unreachable!(),
        };

        let (actual_id, actual_st) = check_process(snapshot.pid);
        if let Err(SnapshotError::IdentityChanged(reason)) =
            snapshot.validate_identity_with_process(&fresh, actual_id.as_ref(), actual_st.as_ref())
        {
            return Err(WindowSettleError::WindowIdentityChanged {
                reason,
                diagnostic: WindowSettleDiagnostic {
                    expected: expected_bounds.clone(),
                    actual: Some(fresh.bounds.clone()),
                    original: snapshot.original_bounds.clone(),
                    elapsed_ms,
                    samples,
                    identity_verified: false,
                },
            });
        }

        if bounds_within_tolerance(&fresh.bounds, expected_bounds, config.tolerance) {
            consecutive_expected += 1;
        } else {
            consecutive_expected = 0;
        }

        if let Some(prev) = &prev_bounds {
            if bounds_within_tolerance(&fresh.bounds, prev, config.tolerance) {
                consecutive_same += 1;
            } else {
                consecutive_same = 1;
                saw_change_between_samples = true;
            }
        } else {
            consecutive_same = 1;
        }

        prev_bounds = Some(fresh.bounds.clone());

        if consecutive_expected >= config.consecutive_matching {
            return Ok(WindowSettleReport {
                window: fresh,
                elapsed_ms,
                samples,
                identity_verified: true,
            });
        }

        let now_after = now_fn();
        if now_after >= deadline {
            break;
        }

        let remaining = deadline.saturating_duration_since(now_after);
        sleep_fn(config.poll_interval.min(remaining));
    }

    let elapsed_ms = now_fn().saturating_duration_since(start).as_millis() as u64;
    let actual_bounds = prev_bounds;
    let diag = WindowSettleDiagnostic {
        expected: expected_bounds.clone(),
        actual: actual_bounds.clone(),
        original: snapshot.original_bounds.clone(),
        elapsed_ms,
        samples,
        identity_verified: true,
    };

    let waiting_for_original =
        bounds_within_tolerance(expected_bounds, &snapshot.original_bounds, config.tolerance);
    let settled_at_original = !waiting_for_original
        && actual_bounds
            .as_ref()
            .is_some_and(|b| bounds_within_tolerance(b, &snapshot.original_bounds, config.tolerance))
        && (consecutive_same >= config.consecutive_matching || !saw_change_between_samples);

    if settled_at_original {
        Err(WindowSettleError::WindowServerSettleTimeout(diag))
    } else if consecutive_same >= config.consecutive_matching {
        Err(WindowSettleError::UnexpectedSettledGeometry(diag))
    } else {
        Err(WindowSettleError::WindowServerGeometryUnstable(diag))
    }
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
    discover: Discover,
    check_process: ProcessCheck,
    set_bounds: SetBounds,
) -> Result<SingleWindowAxReport, SingleWindowAxError<D, S>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    SetBounds: FnMut(u32, &DiscoveredWindow, &WindowBounds) -> Result<(), S>,
{
    execute_single_window_ax_with_settle(
        snapshots,
        rollback_after_verify,
        WindowSettleConfig::default(),
        discover,
        check_process,
        set_bounds,
        std::time::Instant::now,
        std::thread::sleep,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn execute_single_window_ax_with_settle<
    D,
    S,
    Discover,
    ProcessCheck,
    SetBounds,
    Now,
    Sleep,
>(
    snapshots: &[WindowSnapshot],
    rollback_after_verify: bool,
    settle_config: WindowSettleConfig,
    mut discover: Discover,
    mut check_process: ProcessCheck,
    mut set_bounds: SetBounds,
    mut now_fn: Now,
    mut sleep_fn: Sleep,
) -> Result<SingleWindowAxReport, SingleWindowAxError<D, S>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    SetBounds: FnMut(u32, &DiscoveredWindow, &WindowBounds) -> Result<(), S>,
    Now: FnMut() -> std::time::Instant,
    Sleep: FnMut(std::time::Duration),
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
            if let Err(rb_err) = attempt_single_rollback_with_settle(
                snapshot,
                settle_config,
                &mut discover,
                &mut check_process,
                &mut set_bounds,
                &mut now_fn,
                &mut sleep_fn,
            ) {
                return Err(SingleWindowAxError::RollbackFailed {
                    apply_error,
                    rollback_error: rb_err,
                });
            }
            return Err(SingleWindowAxError::Adapter(apply_error));
        }
    }

    // 4. Post-apply verification: bounded WindowServer settle poll with full identity check.
    let post_fresh = if is_noop {
        let post_windows = discover()
            .map_err(WindowAdapterError::Discovery)
            .map_err(SingleWindowAxError::Adapter)?;
        let post_fresh =
            find_fresh_window(&post_windows, snapshot.window_id).map_err(SingleWindowAxError::Adapter)?;
        let (post_id, post_st) = check_process(snapshot.pid);
        snapshot
            .validate_identity_with_process(&post_fresh, post_id.as_ref(), post_st.as_ref())
            .and_then(|()| snapshot.validate_fresh(&post_fresh, WindowTransactionPhase::Target))
            .map_err(WindowAdapterError::Snapshot)
            .map_err(SingleWindowAxError::Adapter)?;
        post_fresh
    } else {
        match wait_for_window_geometry_settle_with_clock(
            snapshot,
            &snapshot.target_bounds,
            settle_config,
            &mut discover,
            &mut check_process,
            &mut now_fn,
            &mut sleep_fn,
        ) {
            Ok(report) => report.window,
            Err(settle_err)
                if matches!(
                    settle_err,
                    WindowSettleError::WindowIdentityChanged { .. }
                        | WindowSettleError::WindowDisappeared(_)
                        | WindowSettleError::AmbiguousWindow { .. }
                ) =>
            {
                // Identity changed or window disappeared: stop immediately, do NOT send AX commands.
                return Err(SingleWindowAxError::Adapter(WindowAdapterError::Settle(
                    settle_err,
                )));
            }
            Err(settle_err) => {
                let apply_error = WindowAdapterError::Settle(settle_err);
                if let Err(rb_err) = attempt_single_rollback_with_settle(
                    snapshot,
                    settle_config,
                    &mut discover,
                    &mut check_process,
                    &mut set_bounds,
                    &mut now_fn,
                    &mut sleep_fn,
                ) {
                    return Err(SingleWindowAxError::RollbackFailed {
                        apply_error,
                        rollback_error: rb_err,
                    });
                }
                return Err(SingleWindowAxError::Adapter(apply_error));
            }
        }
    };

    // 5. Optional verified rollback (for single-window reversible smoke testing).
    if rollback_after_verify && !is_noop {
        if let Err(rollback_error) = attempt_single_rollback_with_settle(
            snapshot,
            settle_config,
            &mut discover,
            &mut check_process,
            &mut set_bounds,
            &mut now_fn,
            &mut sleep_fn,
        ) {
            return Err(SingleWindowAxError::RollbackFailed {
                apply_error: WindowAdapterError::Snapshot(
                    SnapshotError::GeometryDoesNotMatch(WindowTransactionPhase::Original),
                ),
                rollback_error,
            });
        }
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

fn attempt_single_rollback_with_settle<D, S, Discover, ProcessCheck, SetBounds, Now, Sleep>(
    snapshot: &WindowSnapshot,
    settle_config: WindowSettleConfig,
    discover: &mut Discover,
    check_process: &mut ProcessCheck,
    set_bounds: &mut SetBounds,
    now_fn: &mut Now,
    sleep_fn: &mut Sleep,
) -> Result<(), WindowAdapterError<D, S>>
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    SetBounds: FnMut(u32, &DiscoveredWindow, &WindowBounds) -> Result<(), S>,
    Now: FnMut() -> std::time::Instant,
    Sleep: FnMut(std::time::Duration),
{
    let windows = discover().map_err(WindowAdapterError::Discovery)?;
    let fresh = find_fresh_window(&windows, snapshot.window_id)?;
    let (actual_id, actual_st) = check_process(snapshot.pid);
    snapshot
        .validate_identity_with_process(&fresh, actual_id.as_ref(), actual_st.as_ref())
        .map_err(WindowAdapterError::Snapshot)?;

    // Never trust a single CGWindowList read as proof of Original: require settled Original
    // across `consecutive_matching` samples before skipping rollback.
    let fresh_for_restore = if bounds_within_tolerance(
        &fresh.bounds,
        &snapshot.original_bounds,
        settle_config.tolerance,
    ) {
        match wait_for_window_geometry_settle_with_clock(
            snapshot,
            &snapshot.original_bounds,
            settle_config,
            &mut *discover,
            &mut *check_process,
            &mut *now_fn,
            &mut *sleep_fn,
        ) {
            Ok(_) => return Ok(()),
            Err(err)
                if matches!(
                    err,
                    WindowSettleError::WindowIdentityChanged { .. }
                        | WindowSettleError::WindowDisappeared(_)
                        | WindowSettleError::AmbiguousWindow { .. }
                ) =>
            {
                return Err(WindowAdapterError::Settle(err))
            }
            Err(_) => {
                // Re-discover and re-verify full identity before issuing restricted restore.
                let recheck_windows = discover().map_err(WindowAdapterError::Discovery)?;
                let recheck_fresh = find_fresh_window(&recheck_windows, snapshot.window_id)?;
                let (recheck_id, recheck_st) = check_process(snapshot.pid);
                snapshot
                    .validate_identity_with_process(
                        &recheck_fresh,
                        recheck_id.as_ref(),
                        recheck_st.as_ref(),
                    )
                    .map_err(WindowAdapterError::Snapshot)?;
                recheck_fresh
            }
        }
    } else {
        fresh
    };

    set_bounds(snapshot.pid, &fresh_for_restore, &snapshot.original_bounds)
        .map_err(WindowAdapterError::Setter)?;

    wait_for_window_geometry_settle_with_clock(
        snapshot,
        &snapshot.original_bounds,
        settle_config,
        discover,
        check_process,
        now_fn,
        sleep_fn,
    )
    .map(|_| ())
    .map_err(WindowAdapterError::Settle)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualWindowRole {
    FabricAuthoritative,
    NeoForgeVisualDelegate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowCandidate {
    pub role: DualWindowRole,
    pub loader: String,
    pub expected_window_id: u32,
    pub expected_pid: u32,
    pub expected_identity: Option<PeerIdentity>,
    pub expected_start_time: Option<ProcessStartTime>,
    pub expected_owner: Option<String>,
    pub expected_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowPreflightRequest {
    pub fabric: DualWindowCandidate,
    pub neoforge: DualWindowCandidate,
    pub display_id: Option<u32>,
    pub direction: LayoutDirection,
    pub constraints: LayoutConstraints,
    pub stability_config: GeometryStabilityConfig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedWindowIdentity {
    pub role: DualWindowRole,
    pub loader: String,
    pub window_id: u32,
    pub pid: u32,
    pub peer_identity: PeerIdentity,
    pub start_time: ProcessStartTime,
    pub owner_name: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowFrames {
    pub fabric: WindowBounds,
    pub neoforge: WindowBounds,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DisplayTopologySnapshot {
    pub target_display_id: u32,
    pub target_display: DisplayGeometry,
    pub displays: Vec<DisplayGeometry>,
}

#[derive(Debug, Clone, PartialEq)]
struct PreflightProvenance {
    authentic: bool,
    display_bounds: WindowBounds,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowPreflightReport {
    pub fabric_identity: VerifiedWindowIdentity,
    pub neoforge_identity: VerifiedWindowIdentity,
    pub original_frames: DualWindowFrames,
    pub proposed_frames: DualWindowFrames,
    pub display_topology: DisplayTopologySnapshot,
    pub identity_verified: bool,
    pub geometry_stable: bool,
    pub layout_valid: bool,
    pub transaction_ready: bool,
    preflight_provenance: PreflightProvenance,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DualWindowPreflightError<D> {
    InvalidConfig,
    RoleReversed,
    DuplicateWindowId { window_id: u32 },
    Discovery(D),
    WindowNotFound {
        role: DualWindowRole,
        window_id: u32,
    },
    AmbiguousWindow {
        role: DualWindowRole,
        window_id: u32,
        count: usize,
    },
    IncompleteProcessIdentity {
        role: DualWindowRole,
        pid: u32,
    },
    IdentityMismatch {
        role: DualWindowRole,
        reason: &'static str,
    },
    IdentityChangedDuringPreflight {
        role: DualWindowRole,
        reason: &'static str,
    },
    CrossedWindowIdentity {
        reason: &'static str,
    },
    GeometryUnstable {
        role: DualWindowRole,
        window_id: u32,
        samples_taken: usize,
    },
    GeometryDriftedDuringPreflight {
        role: DualWindowRole,
        window_id: u32,
    },
    DisplayTopologyInvalid(LayoutError),
    DisplayTopologyChanged,
    LayoutOutOfBounds {
        role: DualWindowRole,
        proposed: WindowBounds,
        display_bounds: WindowBounds,
    },
}

fn verify_candidate_window_live<D>(
    candidate: &DualWindowCandidate,
    windows: &[DiscoveredWindow],
    check_process: &mut impl FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
) -> Result<(DiscoveredWindow, VerifiedWindowIdentity), DualWindowPreflightError<D>> {
    if candidate.expected_window_id == 0 {
        return Err(DualWindowPreflightError::WindowNotFound {
            role: candidate.role,
            window_id: 0,
        });
    }
    if candidate.expected_pid == 0 {
        return Err(DualWindowPreflightError::IncompleteProcessIdentity {
            role: candidate.role,
            pid: 0,
        });
    }

    let mut matches = windows
        .iter()
        .filter(|w| w.window_id == candidate.expected_window_id);
    let Some(first) = matches.next() else {
        return Err(DualWindowPreflightError::WindowNotFound {
            role: candidate.role,
            window_id: candidate.expected_window_id,
        });
    };
    let count = 1 + matches.count();
    if count != 1 {
        return Err(DualWindowPreflightError::AmbiguousWindow {
            role: candidate.role,
            window_id: candidate.expected_window_id,
            count,
        });
    }
    let fresh = first.clone();

    if fresh.pid != candidate.expected_pid {
        return Err(DualWindowPreflightError::IdentityMismatch {
            role: candidate.role,
            reason: "PID",
        });
    }

    let title = fresh
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .ok_or(DualWindowPreflightError::IdentityMismatch {
            role: candidate.role,
            reason: "title",
        })?
        .to_owned();

    if let Some(expected_owner) = &candidate.expected_owner {
        if fresh.owner_name.as_ref() != Some(expected_owner) {
            return Err(DualWindowPreflightError::IdentityMismatch {
                role: candidate.role,
                reason: "owner",
            });
        }
    }
    if let Some(expected_title) = &candidate.expected_title {
        if &title != expected_title {
            return Err(DualWindowPreflightError::IdentityMismatch {
                role: candidate.role,
                reason: "title",
            });
        }
    }
    if !valid_bounds(&fresh.bounds) {
        return Err(DualWindowPreflightError::GeometryDriftedDuringPreflight {
            role: candidate.role,
            window_id: fresh.window_id,
        });
    }

    let (actual_id_opt, actual_st_opt) = check_process(fresh.pid);
    let (Some(peer_identity), Some(start_time)) = (actual_id_opt, actual_st_opt) else {
        return Err(DualWindowPreflightError::IncompleteProcessIdentity {
            role: candidate.role,
            pid: fresh.pid,
        });
    };

    if peer_identity.pid != fresh.pid {
        return Err(DualWindowPreflightError::IdentityMismatch {
            role: candidate.role,
            reason: "peer pid",
        });
    }
    if let Some(expected_id) = &candidate.expected_identity {
        if &peer_identity != expected_id {
            return Err(DualWindowPreflightError::IdentityMismatch {
                role: candidate.role,
                reason: "peer audit_token/pid_version",
            });
        }
    }
    if let Some(expected_st) = &candidate.expected_start_time {
        if &start_time != expected_st {
            return Err(DualWindowPreflightError::IdentityMismatch {
                role: candidate.role,
                reason: "process start_time",
            });
        }
    }

    let verified = VerifiedWindowIdentity {
        role: candidate.role,
        loader: candidate.loader.clone(),
        window_id: fresh.window_id,
        pid: fresh.pid,
        peer_identity,
        start_time,
        owner_name: fresh.owner_name.clone(),
        title,
    };

    Ok((fresh, verified))
}

fn ensure_identities_unchanged<D>(
    baseline: &VerifiedWindowIdentity,
    current_win: &DiscoveredWindow,
    current_ver: &VerifiedWindowIdentity,
) -> Result<(), DualWindowPreflightError<D>> {
    if current_win.window_id != baseline.window_id {
        return Err(DualWindowPreflightError::IdentityChangedDuringPreflight {
            role: baseline.role,
            reason: "window_id",
        });
    }
    if current_ver.pid != baseline.pid {
        return Err(DualWindowPreflightError::IdentityChangedDuringPreflight {
            role: baseline.role,
            reason: "PID",
        });
    }
    if current_ver.owner_name != baseline.owner_name {
        return Err(DualWindowPreflightError::IdentityChangedDuringPreflight {
            role: baseline.role,
            reason: "owner",
        });
    }
    if current_ver.title != baseline.title {
        return Err(DualWindowPreflightError::IdentityChangedDuringPreflight {
            role: baseline.role,
            reason: "title",
        });
    }
    if current_ver.peer_identity != baseline.peer_identity {
        return Err(DualWindowPreflightError::IdentityChangedDuringPreflight {
            role: baseline.role,
            reason: "peer audit_token/pid_version",
        });
    }
    if current_ver.start_time != baseline.start_time {
        return Err(DualWindowPreflightError::IdentityChangedDuringPreflight {
            role: baseline.role,
            reason: "process start_time",
        });
    }
    Ok(())
}

fn ensure_distinct_identities<D>(
    fabric: &VerifiedWindowIdentity,
    neoforge: &VerifiedWindowIdentity,
) -> Result<(), DualWindowPreflightError<D>> {
    if fabric.window_id == neoforge.window_id {
        return Err(DualWindowPreflightError::DuplicateWindowId {
            window_id: fabric.window_id,
        });
    }
    if fabric.pid == neoforge.pid {
        return Err(DualWindowPreflightError::CrossedWindowIdentity {
            reason: "fabric and neoforge share the same PID",
        });
    }
    if fabric.peer_identity.audit_token == neoforge.peer_identity.audit_token {
        return Err(DualWindowPreflightError::CrossedWindowIdentity {
            reason: "fabric and neoforge share the same audit_token",
        });
    }
    if fabric.title == neoforge.title && fabric.owner_name == neoforge.owner_name {
        return Err(DualWindowPreflightError::CrossedWindowIdentity {
            reason: "fabric and neoforge have indistinguishable owner/title",
        });
    }
    Ok(())
}

fn bounds_contained_in_display(bounds: &WindowBounds, display: &DisplayGeometry) -> bool {
    const EPSILON: f64 = 0.5;
    valid_bounds(bounds)
        && bounds.x >= display.bounds.x - EPSILON
        && bounds.y >= display.bounds.y - EPSILON
        && (bounds.x + bounds.width) <= (display.bounds.x + display.bounds.width) + EPSILON
        && (bounds.y + bounds.height) <= (display.bounds.y + display.bounds.height) + EPSILON
}

/// Read-only dual-window coordination & transaction preflight.
///
/// Validates both Fabric (authoritative) and NeoForge (visual delegate) identities,
/// dual-window geometry stability, display topology consistency, and layout bounds
/// without issuing any AX or window mutations. `transaction_ready` is always `false`.
pub fn build_dual_window_read_only_preflight<
    D,
    DiscoverWindows,
    DiscoverDisplays,
    ProcessCheck,
>(
    request: &DualWindowPreflightRequest,
    discover_windows: DiscoverWindows,
    discover_displays: DiscoverDisplays,
    check_process: ProcessCheck,
) -> Result<DualWindowPreflightReport, DualWindowPreflightError<D>>
where
    DiscoverWindows: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    DiscoverDisplays: FnMut() -> Result<Vec<DisplayGeometry>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
{
    build_dual_window_read_only_preflight_with_clock(
        request,
        discover_windows,
        discover_displays,
        check_process,
        std::time::Instant::now,
        std::thread::sleep,
    )
}

pub fn build_dual_window_read_only_preflight_with_clock<
    D,
    DiscoverWindows,
    DiscoverDisplays,
    ProcessCheck,
    Now,
    Sleep,
>(
    request: &DualWindowPreflightRequest,
    mut discover_windows: DiscoverWindows,
    mut discover_displays: DiscoverDisplays,
    mut check_process: ProcessCheck,
    mut now_fn: Now,
    mut sleep_fn: Sleep,
) -> Result<DualWindowPreflightReport, DualWindowPreflightError<D>>
where
    DiscoverWindows: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    DiscoverDisplays: FnMut() -> Result<Vec<DisplayGeometry>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    Now: FnMut() -> std::time::Instant,
    Sleep: FnMut(std::time::Duration),
{
    // 1. Validate roles (Fabric = authoritative, NeoForge = visual delegate) & config.
    if request.fabric.role != DualWindowRole::FabricAuthoritative
        || request.neoforge.role != DualWindowRole::NeoForgeVisualDelegate
        || request.fabric.loader.eq_ignore_ascii_case(&request.neoforge.loader)
        || !request.fabric.loader.eq_ignore_ascii_case("fabric")
        || !request.neoforge.loader.eq_ignore_ascii_case("neoforge")
    {
        return Err(DualWindowPreflightError::RoleReversed);
    }
    if request.fabric.expected_window_id == request.neoforge.expected_window_id {
        return Err(DualWindowPreflightError::DuplicateWindowId {
            window_id: request.fabric.expected_window_id,
        });
    }
    let cfg = request.stability_config;
    if cfg.required_consecutive == 0 || !cfg.tolerance.is_finite() || cfg.tolerance < 0.0 {
        return Err(DualWindowPreflightError::InvalidConfig);
    }

    // 2. Initial display topology & layout plan validation.
    let initial_displays = discover_displays().map_err(DualWindowPreflightError::Discovery)?;
    let layout_plan = match request.display_id {
        Some(display_id) => window_layout::plan_on_display_id(
            &initial_displays,
            display_id,
            2,
            request.direction,
            request.constraints,
        ),
        None => window_layout::plan_on_main_display(
            &initial_displays,
            2,
            request.direction,
            request.constraints,
        ),
    }
    .map_err(DualWindowPreflightError::DisplayTopologyInvalid)?;

    let target_display = initial_displays
        .iter()
        .find(|d| d.display_id == layout_plan.display_id)
        .cloned()
        .ok_or(DualWindowPreflightError::DisplayTopologyInvalid(
            LayoutError::DisplayNotFound(layout_plan.display_id),
        ))?;

    let display_bounds = target_display.bounds.clone();
    let proposed_fabric = layout_plan.placements[0].bounds.clone();
    let proposed_neoforge = layout_plan.placements[1].bounds.clone();
    if !bounds_contained_in_display(&proposed_fabric, &target_display) {
        return Err(DualWindowPreflightError::LayoutOutOfBounds {
            role: DualWindowRole::FabricAuthoritative,
            proposed: proposed_fabric,
            display_bounds,
        });
    }
    if !bounds_contained_in_display(&proposed_neoforge, &target_display) {
        return Err(DualWindowPreflightError::LayoutOutOfBounds {
            role: DualWindowRole::NeoForgeVisualDelegate,
            proposed: proposed_neoforge,
            display_bounds,
        });
    }

    // 3. Initial live discovery + full identity check for both windows.
    let initial_windows = discover_windows().map_err(DualWindowPreflightError::Discovery)?;
    let (mut latest_fabric_win, fabric_baseline) =
        verify_candidate_window_live(&request.fabric, &initial_windows, &mut check_process)?;
    let (mut latest_neoforge_win, neoforge_baseline) =
        verify_candidate_window_live(&request.neoforge, &initial_windows, &mut check_process)?;
    ensure_distinct_identities(&fabric_baseline, &neoforge_baseline)?;

    // 4. Synchronized dual-window geometry stability & identity continuity loop.
    let start = now_fn();
    let deadline = start + cfg.timeout;
    let mut fabric_anchor = latest_fabric_win.bounds.clone();
    let mut neoforge_anchor = latest_neoforge_win.bounds.clone();
    let mut fabric_consecutive = 1usize;
    let mut neoforge_consecutive = 1usize;
    let mut samples_taken = 1usize;

    while fabric_consecutive < cfg.required_consecutive
        || neoforge_consecutive < cfg.required_consecutive
    {
        let now = now_fn();
        if now >= deadline {
            let failing_role = if fabric_consecutive < cfg.required_consecutive {
                DualWindowRole::FabricAuthoritative
            } else {
                DualWindowRole::NeoForgeVisualDelegate
            };
            let failing_id = match failing_role {
                DualWindowRole::FabricAuthoritative => fabric_baseline.window_id,
                DualWindowRole::NeoForgeVisualDelegate => neoforge_baseline.window_id,
            };
            return Err(DualWindowPreflightError::GeometryUnstable {
                role: failing_role,
                window_id: failing_id,
                samples_taken,
            });
        }

        let remaining = deadline.saturating_duration_since(now);
        sleep_fn(cfg.sample_interval.min(remaining));

        let cur_displays = discover_displays().map_err(DualWindowPreflightError::Discovery)?;
        if cur_displays != initial_displays {
            return Err(DualWindowPreflightError::DisplayTopologyChanged);
        }

        let cur_windows = discover_windows().map_err(DualWindowPreflightError::Discovery)?;
        let (cur_fabric_win, cur_fabric_ver) =
            verify_candidate_window_live(&request.fabric, &cur_windows, &mut check_process)
                .map_err(|err| match err {
                    DualWindowPreflightError::IdentityMismatch { role, reason } => {
                        DualWindowPreflightError::IdentityChangedDuringPreflight { role, reason }
                    }
                    other => other,
                })?;
        let (cur_neoforge_win, cur_neoforge_ver) =
            verify_candidate_window_live(&request.neoforge, &cur_windows, &mut check_process)
                .map_err(|err| match err {
                    DualWindowPreflightError::IdentityMismatch { role, reason } => {
                        DualWindowPreflightError::IdentityChangedDuringPreflight { role, reason }
                    }
                    other => other,
                })?;

        ensure_identities_unchanged(&fabric_baseline, &cur_fabric_win, &cur_fabric_ver)?;
        ensure_identities_unchanged(&neoforge_baseline, &cur_neoforge_win, &cur_neoforge_ver)?;
        ensure_distinct_identities(&cur_fabric_ver, &cur_neoforge_ver)?;

        samples_taken += 1;
        if bounds_within_tolerance(&cur_fabric_win.bounds, &fabric_anchor, cfg.tolerance) {
            fabric_consecutive += 1;
        } else {
            fabric_consecutive = 1;
            fabric_anchor = cur_fabric_win.bounds.clone();
        }
        if bounds_within_tolerance(&cur_neoforge_win.bounds, &neoforge_anchor, cfg.tolerance) {
            neoforge_consecutive += 1;
        } else {
            neoforge_consecutive = 1;
            neoforge_anchor = cur_neoforge_win.bounds.clone();
        }

        latest_fabric_win = cur_fabric_win;
        latest_neoforge_win = cur_neoforge_win;
    }

    // 5. Final display topology + window geometry consistency check (no drift after stabilization).
    let final_displays = discover_displays().map_err(DualWindowPreflightError::Discovery)?;
    if final_displays != initial_displays {
        return Err(DualWindowPreflightError::DisplayTopologyChanged);
    }

    let target_display_bounds = target_display.bounds.clone();
    Ok(DualWindowPreflightReport {
        fabric_identity: fabric_baseline,
        neoforge_identity: neoforge_baseline,
        original_frames: DualWindowFrames {
            fabric: latest_fabric_win.bounds,
            neoforge: latest_neoforge_win.bounds,
        },
        proposed_frames: DualWindowFrames {
            fabric: proposed_fabric,
            neoforge: proposed_neoforge,
        },
        display_topology: DisplayTopologySnapshot {
            target_display_id: layout_plan.display_id,
            target_display,
            displays: final_displays,
        },
        identity_verified: true,
        geometry_stable: true,
        layout_valid: true,
        transaction_ready: false,
        preflight_provenance: PreflightProvenance {
            authentic: true,
            display_bounds: target_display_bounds,
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualWindowTransactionState {
    Planned,
    Applying,
    Verifying,
    RollingBack,
    /// Simulated commit only — never grants real OS/AX execution authority.
    Committed,
    RolledBack,
    RollbackIncomplete,
    Aborted,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowTransactionStep {
    pub role: DualWindowRole,
    pub loader: String,
    pub window_id: u32,
    pub pid: u32,
    pub peer_identity: PeerIdentity,
    pub start_time: ProcessStartTime,
    pub owner_name: Option<String>,
    pub title: String,
    pub from_bounds: WindowBounds,
    pub to_bounds: WindowBounds,
}

/// Unforgeable seal binding a `DualWindowTransactionPlan` to its originating
/// `DualWindowPreflightReport`, both identities, original/target bounds, and display bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowPlanSeal {
    provenance_authentic: bool,
    fabric_identity: VerifiedWindowIdentity,
    neoforge_identity: VerifiedWindowIdentity,
    original_frames: DualWindowFrames,
    target_frames: DualWindowFrames,
    display_geometry: DisplayGeometry,
    transaction_ready_at_seal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DualWindowPlanIntegrity {
    Valid,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DualWindowPlanIntegrityError {
    ForgedPreflightProvenance,
    ForgedTransactionReady,
    PlanFieldTampered(&'static str),
    RoleSwapped,
    DuplicateWindowId { window_id: u32 },
    DuplicatePid { pid: u32 },
    CrossedAuditToken,
    TargetOutOfDisplayBounds {
        role: DualWindowRole,
        target: WindowBounds,
        display_bounds: WindowBounds,
    },
    DisplayTopologyMismatch,
    PreflightExpired {
        role: DualWindowRole,
        reason: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowTransactionPlan {
    pub preflight_verified: bool,
    pub fabric_identity: VerifiedWindowIdentity,
    pub neoforge_identity: VerifiedWindowIdentity,
    pub original_frames: DualWindowFrames,
    pub target_frames: DualWindowFrames,
    pub display_topology: DisplayTopologySnapshot,
    pub apply_steps: Vec<DualWindowTransactionStep>,
    pub rollback_steps: Vec<DualWindowTransactionStep>,
    pub state: DualWindowTransactionState,
    pub failure_policy: &'static str,
    pub transaction_ready: bool,
    seal: DualWindowPlanSeal,
}

impl DualWindowTransactionPlan {
    pub fn seal(&self) -> &DualWindowPlanSeal {
        &self.seal
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DualWindowPlanError {
    PreflightNotVerified(&'static str),
    ForgedTransactionReady,
    RoleMismatch,
    CrossedOrDuplicateIdentity(&'static str),
    InvalidGeometry(&'static str),
}

fn make_tx_step(
    id: &VerifiedWindowIdentity,
    from_bounds: WindowBounds,
    to_bounds: WindowBounds,
) -> DualWindowTransactionStep {
    DualWindowTransactionStep {
        role: id.role,
        loader: id.loader.clone(),
        window_id: id.window_id,
        pid: id.pid,
        peer_identity: id.peer_identity.clone(),
        start_time: id.start_time.clone(),
        owner_name: id.owner_name.clone(),
        title: id.title.clone(),
        from_bounds,
        to_bounds,
    }
}

/// Builds a pure-data dual-window transaction plan from a verified B-4 preflight report.
/// `transaction_ready` is always `false`.
pub fn build_dual_window_transaction_plan(
    preflight: &DualWindowPreflightReport,
) -> Result<DualWindowTransactionPlan, DualWindowPlanError> {
    if !preflight.preflight_provenance.authentic {
        return Err(DualWindowPlanError::PreflightNotVerified(
            "forged preflight provenance",
        ));
    }
    if preflight.transaction_ready {
        return Err(DualWindowPlanError::ForgedTransactionReady);
    }
    if !preflight.identity_verified {
        return Err(DualWindowPlanError::PreflightNotVerified("identity_verified=false"));
    }
    if !preflight.geometry_stable {
        return Err(DualWindowPlanError::PreflightNotVerified("geometry_stable=false"));
    }
    if !preflight.layout_valid {
        return Err(DualWindowPlanError::PreflightNotVerified("layout_valid=false"));
    }
    if preflight.fabric_identity.role != DualWindowRole::FabricAuthoritative
        || preflight.neoforge_identity.role != DualWindowRole::NeoForgeVisualDelegate
    {
        return Err(DualWindowPlanError::RoleMismatch);
    }
    if let Err(DualWindowPreflightError::DuplicateWindowId { .. })
    | Err(DualWindowPreflightError::CrossedWindowIdentity { .. }) =
        ensure_distinct_identities::<&'static str>(
            &preflight.fabric_identity,
            &preflight.neoforge_identity,
        )
    {
        return Err(DualWindowPlanError::CrossedOrDuplicateIdentity(
            "fabric and neoforge identities are not distinct",
        ));
    }
    if !valid_bounds(&preflight.original_frames.fabric)
        || !valid_bounds(&preflight.original_frames.neoforge)
        || !valid_bounds(&preflight.proposed_frames.fabric)
        || !valid_bounds(&preflight.proposed_frames.neoforge)
    {
        return Err(DualWindowPlanError::InvalidGeometry(
            "invalid original or proposed bounds",
        ));
    }

    let apply_steps = vec![
        make_tx_step(
            &preflight.fabric_identity,
            preflight.original_frames.fabric.clone(),
            preflight.proposed_frames.fabric.clone(),
        ),
        make_tx_step(
            &preflight.neoforge_identity,
            preflight.original_frames.neoforge.clone(),
            preflight.proposed_frames.neoforge.clone(),
        ),
    ];

    let rollback_steps = vec![
        make_tx_step(
            &preflight.neoforge_identity,
            preflight.proposed_frames.neoforge.clone(),
            preflight.original_frames.neoforge.clone(),
        ),
        make_tx_step(
            &preflight.fabric_identity,
            preflight.proposed_frames.fabric.clone(),
            preflight.original_frames.fabric.clone(),
        ),
    ];

    let seal = DualWindowPlanSeal {
        provenance_authentic: preflight.preflight_provenance.authentic,
        fabric_identity: preflight.fabric_identity.clone(),
        neoforge_identity: preflight.neoforge_identity.clone(),
        original_frames: preflight.original_frames.clone(),
        target_frames: preflight.proposed_frames.clone(),
        display_geometry: preflight.display_topology.target_display.clone(),
        transaction_ready_at_seal: false,
    };

    Ok(DualWindowTransactionPlan {
        preflight_verified: true,
        fabric_identity: preflight.fabric_identity.clone(),
        neoforge_identity: preflight.neoforge_identity.clone(),
        original_frames: preflight.original_frames.clone(),
        target_frames: preflight.proposed_frames.clone(),
        display_topology: preflight.display_topology.clone(),
        apply_steps,
        rollback_steps,
        state: DualWindowTransactionState::Planned,
        failure_policy: "fail_closed_reverse_rollback_memory_only",
        transaction_ready: false,
        seal,
    })
}

/// Validates plan seal, field immutability, role ordering, display containment,
/// and live window/process freshness to reject tampered or expired plans.
pub fn validate_dual_window_plan_integrity(
    plan: &DualWindowTransactionPlan,
    current_displays: &[DisplayGeometry],
    current_windows: &[DiscoveredWindow],
    mut check_process: impl FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
) -> Result<DualWindowPlanIntegrity, DualWindowPlanIntegrityError> {
    if !plan.seal.provenance_authentic {
        return Err(DualWindowPlanIntegrityError::ForgedPreflightProvenance);
    }
    if plan.transaction_ready || plan.seal.transaction_ready_at_seal {
        return Err(DualWindowPlanIntegrityError::ForgedTransactionReady);
    }
    if !plan.preflight_verified {
        return Err(DualWindowPlanIntegrityError::PlanFieldTampered(
            "preflight_verified=false",
        ));
    }
    if plan.fabric_identity != plan.seal.fabric_identity {
        return Err(DualWindowPlanIntegrityError::PlanFieldTampered(
            "fabric_identity",
        ));
    }
    if plan.neoforge_identity != plan.seal.neoforge_identity {
        return Err(DualWindowPlanIntegrityError::PlanFieldTampered(
            "neoforge_identity",
        ));
    }
    if plan.original_frames != plan.seal.original_frames {
        return Err(DualWindowPlanIntegrityError::PlanFieldTampered(
            "original_frames",
        ));
    }
    if plan.target_frames != plan.seal.target_frames {
        return Err(DualWindowPlanIntegrityError::PlanFieldTampered(
            "target_frames",
        ));
    }
    if plan.fabric_identity.role != DualWindowRole::FabricAuthoritative
        || plan.neoforge_identity.role != DualWindowRole::NeoForgeVisualDelegate
        || !plan.fabric_identity.loader.eq_ignore_ascii_case("fabric")
        || !plan.neoforge_identity.loader.eq_ignore_ascii_case("neoforge")
    {
        return Err(DualWindowPlanIntegrityError::RoleSwapped);
    }
    if plan.fabric_identity.window_id == plan.neoforge_identity.window_id {
        return Err(DualWindowPlanIntegrityError::DuplicateWindowId {
            window_id: plan.fabric_identity.window_id,
        });
    }
    if plan.fabric_identity.pid == plan.neoforge_identity.pid {
        return Err(DualWindowPlanIntegrityError::DuplicatePid {
            pid: plan.fabric_identity.pid,
        });
    }
    if plan.fabric_identity.peer_identity.audit_token
        == plan.neoforge_identity.peer_identity.audit_token
    {
        return Err(DualWindowPlanIntegrityError::CrossedAuditToken);
    }

    if plan.apply_steps.len() != 2
        || plan.rollback_steps.len() != 2
        || plan.apply_steps[0].role != DualWindowRole::FabricAuthoritative
        || plan.apply_steps[1].role != DualWindowRole::NeoForgeVisualDelegate
        || plan.rollback_steps[0].role != DualWindowRole::NeoForgeVisualDelegate
        || plan.rollback_steps[1].role != DualWindowRole::FabricAuthoritative
        || plan.apply_steps[0].to_bounds != plan.target_frames.fabric
        || plan.apply_steps[1].to_bounds != plan.target_frames.neoforge
        || plan.apply_steps[0].from_bounds != plan.original_frames.fabric
        || plan.apply_steps[1].from_bounds != plan.original_frames.neoforge
    {
        return Err(DualWindowPlanIntegrityError::PlanFieldTampered(
            "apply/rollback steps",
        ));
    }

    let live_display = current_displays
        .iter()
        .find(|d| d.display_id == plan.seal.display_geometry.display_id)
        .ok_or(DualWindowPlanIntegrityError::DisplayTopologyMismatch)?;
    if live_display != &plan.seal.display_geometry {
        return Err(DualWindowPlanIntegrityError::DisplayTopologyMismatch);
    }
    if !bounds_contained_in_display(&plan.target_frames.fabric, live_display) {
        return Err(DualWindowPlanIntegrityError::TargetOutOfDisplayBounds {
            role: DualWindowRole::FabricAuthoritative,
            target: plan.target_frames.fabric.clone(),
            display_bounds: live_display.bounds.clone(),
        });
    }
    if !bounds_contained_in_display(&plan.target_frames.neoforge, live_display) {
        return Err(DualWindowPlanIntegrityError::TargetOutOfDisplayBounds {
            role: DualWindowRole::NeoForgeVisualDelegate,
            target: plan.target_frames.neoforge.clone(),
            display_bounds: live_display.bounds.clone(),
        });
    }

    for (id, expected_orig) in [
        (&plan.fabric_identity, &plan.original_frames.fabric),
        (&plan.neoforge_identity, &plan.original_frames.neoforge),
    ] {
        let mut matches = current_windows.iter().filter(|w| w.window_id == id.window_id);
        let Some(win) = matches.next() else {
            return Err(DualWindowPlanIntegrityError::PreflightExpired {
                role: id.role,
                reason: "window_id missing",
            });
        };
        if matches.next().is_some() {
            return Err(DualWindowPlanIntegrityError::PreflightExpired {
                role: id.role,
                reason: "duplicate window_id",
            });
        }
        if win.pid != id.pid
            || win.owner_name != id.owner_name
            || win.title.as_deref() != Some(id.title.as_str())
        {
            return Err(DualWindowPlanIntegrityError::PreflightExpired {
                role: id.role,
                reason: "window identity changed",
            });
        }
        let (peer_opt, st_opt) = check_process(id.pid);
        let (Some(peer), Some(st)) = (peer_opt, st_opt) else {
            return Err(DualWindowPlanIntegrityError::PreflightExpired {
                role: id.role,
                reason: "process exited or identity unavailable",
            });
        };
        if peer != id.peer_identity || st != id.start_time {
            return Err(DualWindowPlanIntegrityError::PreflightExpired {
                role: id.role,
                reason: "process audit_token/pid_version/start_time changed",
            });
        }
        if !bounds_within_tolerance(&win.bounds, expected_orig, GEOMETRY_TOLERANCE) {
            return Err(DualWindowPlanIntegrityError::PreflightExpired {
                role: id.role,
                reason: "original bounds drifted",
            });
        }
    }

    Ok(DualWindowPlanIntegrity::Valid)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualWindowIdentityCheckpoint {
    PostPreflight,
    PrePermit,
    PreFabricApply,
    PostFabricVerify,
    PreNeoForgeApply,
    PostNeoForgeVerify,
    FinalDualVerify,
    PreRollback { role: DualWindowRole },
    PostRollback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DualWindowIdentityError {
    WindowDisappeared {
        checkpoint: DualWindowIdentityCheckpoint,
        role: DualWindowRole,
        window_id: u32,
    },
    ProcessExited {
        checkpoint: DualWindowIdentityCheckpoint,
        role: DualWindowRole,
        pid: u32,
    },
    IdentityChanged {
        checkpoint: DualWindowIdentityCheckpoint,
        role: DualWindowRole,
        reason: &'static str,
    },
    DisplayTopologyChanged {
        checkpoint: DualWindowIdentityCheckpoint,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowIdentityValidator {
    fabric_identity: VerifiedWindowIdentity,
    neoforge_identity: VerifiedWindowIdentity,
    expected_displays: Vec<DisplayGeometry>,
}

impl DualWindowIdentityValidator {
    pub fn from_plan(plan: &DualWindowTransactionPlan) -> Self {
        Self {
            fabric_identity: plan.fabric_identity.clone(),
            neoforge_identity: plan.neoforge_identity.clone(),
            expected_displays: plan.display_topology.displays.clone(),
        }
    }

    fn validate_single_identity(
        checkpoint: DualWindowIdentityCheckpoint,
        expected: &VerifiedWindowIdentity,
        windows: &[DiscoveredWindow],
        check_process: &mut impl FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    ) -> Result<(), DualWindowIdentityError> {
        let mut matches = windows.iter().filter(|w| w.window_id == expected.window_id);
        let Some(win) = matches.next() else {
            return Err(DualWindowIdentityError::WindowDisappeared {
                checkpoint,
                role: expected.role,
                window_id: expected.window_id,
            });
        };
        if matches.next().is_some() {
            return Err(DualWindowIdentityError::IdentityChanged {
                checkpoint,
                role: expected.role,
                reason: "duplicate window_id",
            });
        }
        if win.pid != expected.pid {
            return Err(DualWindowIdentityError::IdentityChanged {
                checkpoint,
                role: expected.role,
                reason: "PID",
            });
        }
        if win.owner_name != expected.owner_name {
            return Err(DualWindowIdentityError::IdentityChanged {
                checkpoint,
                role: expected.role,
                reason: "owner",
            });
        }
        if win.title.as_deref() != Some(expected.title.as_str()) {
            return Err(DualWindowIdentityError::IdentityChanged {
                checkpoint,
                role: expected.role,
                reason: "title",
            });
        }

        let (peer_opt, st_opt) = check_process(expected.pid);
        let (Some(peer), Some(st)) = (peer_opt, st_opt) else {
            return Err(DualWindowIdentityError::ProcessExited {
                checkpoint,
                role: expected.role,
                pid: expected.pid,
            });
        };
        if peer.pid_version != expected.peer_identity.pid_version {
            return Err(DualWindowIdentityError::IdentityChanged {
                checkpoint,
                role: expected.role,
                reason: "pid_version",
            });
        }
        if peer.audit_token != expected.peer_identity.audit_token {
            return Err(DualWindowIdentityError::IdentityChanged {
                checkpoint,
                role: expected.role,
                reason: "audit_token",
            });
        }
        if st != expected.start_time {
            return Err(DualWindowIdentityError::IdentityChanged {
                checkpoint,
                role: expected.role,
                reason: "process start_time",
            });
        }
        Ok(())
    }

    /// Re-verifies window & process identity continuity at the specified checkpoint.
    ///
    /// Note: macOS window discovery/process checks and AX calls are not atomic at the
    /// WindowServer level; repeated checkpoints minimize but cannot eliminate TOCTOU risk.
    pub fn validate_checkpoint(
        &self,
        checkpoint: DualWindowIdentityCheckpoint,
        windows: &[DiscoveredWindow],
        displays: &[DisplayGeometry],
        mut check_process: impl FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    ) -> Result<(), DualWindowIdentityError> {
        if displays != self.expected_displays.as_slice() {
            return Err(DualWindowIdentityError::DisplayTopologyChanged { checkpoint });
        }

        match checkpoint {
            DualWindowIdentityCheckpoint::PreFabricApply
            | DualWindowIdentityCheckpoint::PostFabricVerify
            | DualWindowIdentityCheckpoint::PreRollback {
                role: DualWindowRole::FabricAuthoritative,
            } => Self::validate_single_identity(
                checkpoint,
                &self.fabric_identity,
                windows,
                &mut check_process,
            ),
            DualWindowIdentityCheckpoint::PreNeoForgeApply
            | DualWindowIdentityCheckpoint::PostNeoForgeVerify
            | DualWindowIdentityCheckpoint::PreRollback {
                role: DualWindowRole::NeoForgeVisualDelegate,
            } => Self::validate_single_identity(
                checkpoint,
                &self.neoforge_identity,
                windows,
                &mut check_process,
            ),
            DualWindowIdentityCheckpoint::PostPreflight
            | DualWindowIdentityCheckpoint::PrePermit
            | DualWindowIdentityCheckpoint::FinalDualVerify
            | DualWindowIdentityCheckpoint::PostRollback => {
                Self::validate_single_identity(
                    checkpoint,
                    &self.fabric_identity,
                    windows,
                    &mut check_process,
                )?;
                Self::validate_single_identity(
                    checkpoint,
                    &self.neoforge_identity,
                    windows,
                    &mut check_process,
                )
            }
        }
    }
}

pub type DualWindowTransactionReport = DualWindowSimulationReport;

pub trait DualWindowTransactionExecutor {
    type Error;
    fn execute(
        &mut self,
        plan: &DualWindowTransactionPlan,
    ) -> Result<DualWindowTransactionReport, Self::Error>;
}

/// Pure in-memory dual-window transaction executor (B6-4).
/// Never touches macOS AX, CoreGraphics, or any real window.
pub struct DualWindowMemorySimulator {
    pub current_windows: Vec<DiscoveredWindow>,
    pub current_processes: Vec<(u32, PeerIdentity, ProcessStartTime)>,
    pub fault: DualWindowFault,
}

impl DualWindowTransactionExecutor for DualWindowMemorySimulator {
    type Error = DualWindowSimulationError;

    fn execute(
        &mut self,
        plan: &DualWindowTransactionPlan,
    ) -> Result<DualWindowTransactionReport, Self::Error> {
        simulate_dual_window_transaction(
            plan,
            &self.current_windows,
            &self.current_processes,
            self.fault.clone(),
        )
    }
}

// --- Stage B-8: System-Level Safety Verification & Fault Recovery Design ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JvmProcessLiveness {
    Running,
    Exited { exit_code: Option<i32> },
    Crashed { signal: Option<i32> },
    Unresponsive,
    IdentityUnconfirmed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JvmLifecycleSnapshot {
    pub role: DualWindowRole,
    pub pid: u32,
    pub peer_identity: Option<PeerIdentity>,
    pub start_time: Option<ProcessStartTime>,
    pub liveness: JvmProcessLiveness,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JvmLifecycleOutcome {
    Healthy,
    Aborted {
        role: DualWindowRole,
        liveness: JvmProcessLiveness,
        allow_recovery_to_role: bool,
        allow_advance_other_window: bool,
        reason: &'static str,
    },
}

pub fn evaluate_dual_jvm_lifecycle(
    fabric_expected: &VerifiedWindowIdentity,
    neoforge_expected: &VerifiedWindowIdentity,
    fabric_live: &JvmLifecycleSnapshot,
    neoforge_live: &JvmLifecycleSnapshot,
) -> JvmLifecycleOutcome {
    for (expected, live) in [
        (fabric_expected, fabric_live),
        (neoforge_expected, neoforge_live),
    ] {
        let identity_ok = live.pid == expected.pid
            && live.peer_identity.as_ref() == Some(&expected.peer_identity)
            && live.start_time.as_ref() == Some(&expected.start_time);
        if !identity_ok {
            return JvmLifecycleOutcome::Aborted {
                role: expected.role,
                liveness: JvmProcessLiveness::IdentityUnconfirmed,
                allow_recovery_to_role: false,
                allow_advance_other_window: false,
                reason: "process identity unconfirmed or PID reused",
            };
        }
        match live.liveness {
            JvmProcessLiveness::Running => {}
            JvmProcessLiveness::Exited { .. } => {
                return JvmLifecycleOutcome::Aborted {
                    role: expected.role,
                    liveness: live.liveness,
                    allow_recovery_to_role: false,
                    allow_advance_other_window: false,
                    reason: "JVM exited; aborting without advancing or restoring exited PID",
                };
            }
            JvmProcessLiveness::Crashed { .. } => {
                return JvmLifecycleOutcome::Aborted {
                    role: expected.role,
                    liveness: live.liveness,
                    allow_recovery_to_role: false,
                    allow_advance_other_window: false,
                    reason: "JVM crashed; aborting without advancing or restoring crashed PID",
                };
            }
            JvmProcessLiveness::Unresponsive => {
                return JvmLifecycleOutcome::Aborted {
                    role: expected.role,
                    liveness: JvmProcessLiveness::Unresponsive,
                    allow_recovery_to_role: false,
                    allow_advance_other_window: false,
                    reason: "JVM unresponsive (distinct from exited); halting forward progress",
                };
            }
            JvmProcessLiveness::IdentityUnconfirmed => {
                return JvmLifecycleOutcome::Aborted {
                    role: expected.role,
                    liveness: JvmProcessLiveness::IdentityUnconfirmed,
                    allow_recovery_to_role: false,
                    allow_advance_other_window: false,
                    reason: "JVM identity unconfirmed; recovery prohibited",
                };
            }
        }
    }
    JvmLifecycleOutcome::Healthy
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayFingerprint {
    pub display_id: u32,
    pub is_main: bool,
    pub origin_x_bits: u64,
    pub origin_y_bits: u64,
    pub width_bits: u64,
    pub height_bits: u64,
    pub pixel_width: usize,
    pub pixel_height: usize,
    pub scale_x_bits: u64,
    pub scale_y_bits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayTopologyFingerprint {
    pub display_count: usize,
    pub main_display_id: Option<u32>,
    pub displays: Vec<DisplayFingerprint>,
}

pub fn capture_display_topology_fingerprint(
    displays: &[DisplayGeometry],
) -> DisplayTopologyFingerprint {
    let mut entries: Vec<DisplayFingerprint> = displays
        .iter()
        .map(|d| DisplayFingerprint {
            display_id: d.display_id,
            is_main: d.is_main,
            origin_x_bits: d.bounds.x.to_bits(),
            origin_y_bits: d.bounds.y.to_bits(),
            width_bits: d.bounds.width.to_bits(),
            height_bits: d.bounds.height.to_bits(),
            pixel_width: d.pixel_width,
            pixel_height: d.pixel_height,
            scale_x_bits: d.scale_x.to_bits(),
            scale_y_bits: d.scale_y.to_bits(),
        })
        .collect();
    entries.sort_by_key(|e| e.display_id);
    let main_display_id = entries.iter().find(|e| e.is_main).map(|e| e.display_id);
    DisplayTopologyFingerprint {
        display_count: entries.len(),
        main_display_id,
        displays: entries,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayTopologyChange {
    Unchanged,
    Invalidated { reason: &'static str },
}

pub fn compare_display_topology(
    expected: &DisplayTopologyFingerprint,
    current: &DisplayTopologyFingerprint,
) -> DisplayTopologyChange {
    if expected.display_count != current.display_count {
        return DisplayTopologyChange::Invalidated {
            reason: "display count changed (hotplug/unplug)",
        };
    }
    if expected.main_display_id != current.main_display_id {
        return DisplayTopologyChange::Invalidated {
            reason: "main display switched",
        };
    }
    if expected.displays.len() != current.displays.len() {
        return DisplayTopologyChange::Invalidated {
            reason: "display list length changed",
        };
    }
    for (a, b) in expected.displays.iter().zip(current.displays.iter()) {
        if a.display_id != b.display_id {
            return DisplayTopologyChange::Invalidated {
                reason: "display ID set changed",
            };
        }
        if a.origin_x_bits != b.origin_x_bits || a.origin_y_bits != b.origin_y_bits {
            return DisplayTopologyChange::Invalidated {
                reason: "display coordinate origin changed",
            };
        }
        if a.width_bits != b.width_bits
            || a.height_bits != b.height_bits
            || a.pixel_width != b.pixel_width
            || a.pixel_height != b.pixel_height
        {
            return DisplayTopologyChange::Invalidated {
                reason: "display logical bounds or resolution changed",
            };
        }
        if a.scale_x_bits != b.scale_x_bits || a.scale_y_bits != b.scale_y_bits {
            return DisplayTopologyChange::Invalidated {
                reason: "display scale_x/scale_y changed",
            };
        }
    }
    DisplayTopologyChange::Unchanged
}

#[derive(Debug, Clone, PartialEq)]
pub enum WindowServerGeometryAssessment {
    GeometryStable {
        bounds: WindowBounds,
        samples: usize,
        elapsed_ms: u64,
    },
    GeometryDrifted {
        observed: WindowBounds,
        expected: WindowBounds,
        samples: usize,
    },
    GeometryIndeterminate {
        reason: &'static str,
        samples: usize,
        elapsed_ms: u64,
    },
}

/// Assesses WindowServer geometry via bounded multi-sample polling and full identity
/// verification (never a single CGWindowListCopyWindowInfo read).
pub fn assess_window_server_geometry<D, Discover, ProcessCheck, Now, Sleep>(
    snapshot: &WindowSnapshot,
    expected_bounds: &WindowBounds,
    settle_config: WindowSettleConfig,
    discover: Discover,
    check_process: ProcessCheck,
    now_fn: Now,
    sleep_fn: Sleep,
) -> WindowServerGeometryAssessment
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    Now: FnMut() -> std::time::Instant,
    Sleep: FnMut(std::time::Duration),
{
    match wait_for_window_geometry_settle_with_clock(
        snapshot,
        expected_bounds,
        settle_config,
        discover,
        check_process,
        now_fn,
        sleep_fn,
    ) {
        Ok(report) => WindowServerGeometryAssessment::GeometryStable {
            bounds: report.window.bounds,
            samples: report.samples,
            elapsed_ms: report.elapsed_ms,
        },
        Err(WindowSettleError::UnexpectedSettledGeometry(diag)) => {
            if let Some(observed) = diag.actual {
                WindowServerGeometryAssessment::GeometryDrifted {
                    observed,
                    expected: diag.expected,
                    samples: diag.samples,
                }
            } else {
                WindowServerGeometryAssessment::GeometryIndeterminate {
                    reason: "settled geometry missing actual bounds",
                    samples: diag.samples,
                    elapsed_ms: diag.elapsed_ms,
                }
            }
        }
        Err(WindowSettleError::WindowServerSettleTimeout(diag)) => {
            if let Some(observed) = diag.actual {
                WindowServerGeometryAssessment::GeometryDrifted {
                    observed,
                    expected: diag.expected,
                    samples: diag.samples,
                }
            } else {
                WindowServerGeometryAssessment::GeometryIndeterminate {
                    reason: "WindowServer settle timeout",
                    samples: diag.samples,
                    elapsed_ms: diag.elapsed_ms,
                }
            }
        }
        Err(WindowSettleError::WindowServerGeometryUnstable(diag)) => {
            WindowServerGeometryAssessment::GeometryIndeterminate {
                reason: "WindowServer geometry unstable; blind retry prohibited",
                samples: diag.samples,
                elapsed_ms: diag.elapsed_ms,
            }
        }
        Err(WindowSettleError::WindowDisappeared(diag)) => {
            WindowServerGeometryAssessment::GeometryIndeterminate {
                reason: "window disappeared during WindowServer assessment",
                samples: diag.samples,
                elapsed_ms: diag.elapsed_ms,
            }
        }
        Err(WindowSettleError::WindowIdentityChanged { diagnostic, .. }) => {
            WindowServerGeometryAssessment::GeometryIndeterminate {
                reason: "window identity changed during WindowServer assessment",
                samples: diagnostic.samples,
                elapsed_ms: diagnostic.elapsed_ms,
            }
        }
        Err(WindowSettleError::AmbiguousWindow {
            elapsed_ms,
            samples,
            ..
        }) => WindowServerGeometryAssessment::GeometryIndeterminate {
            reason: "ambiguous window ID",
            samples,
            elapsed_ms,
        },
        Err(WindowSettleError::Discovery(_)) | Err(WindowSettleError::InvalidConfig) => {
            WindowServerGeometryAssessment::GeometryIndeterminate {
                reason: "discovery or config error during assessment",
                samples: 0,
                elapsed_ms: 0,
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum IndeterminateAxOutcome {
    AxTimeout {
        role: DualWindowRole,
        intended_target: WindowBounds,
        elapsed_ms: u64,
    },
    OutcomeUnknown {
        role: DualWindowRole,
        intended_target: WindowBounds,
        reason: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum IndeterminateRecoveryDecision {
    ConfirmedAtOriginalNoRestore {
        role: DualWindowRole,
        observed: WindowBounds,
    },
    SafeRollbackCandidate {
        role: DualWindowRole,
        observed: WindowBounds,
    },
    AbortRequireRepreflight {
        role: DualWindowRole,
        reason: &'static str,
        allow_ax_retry: bool,
        allow_blind_restore: bool,
    },
}

/// Resolves an `IndeterminateAxOutcome` strictly from fresh read-only evidence.
/// Never retries AX writes, never restores without identity, never treats unknown
/// geometry as original, and never reports unknown outcomes as success.
pub fn resolve_indeterminate_ax_outcome<D, Discover, ProcessCheck, Now, Sleep>(
    outcome: &IndeterminateAxOutcome,
    identity: &VerifiedWindowIdentity,
    original_bounds: &WindowBounds,
    expected_topology: &DisplayTopologyFingerprint,
    current_displays: &[DisplayGeometry],
    live_jvm: &JvmLifecycleSnapshot,
    settle_config: WindowSettleConfig,
    discover: Discover,
    check_process: ProcessCheck,
    now_fn: Now,
    sleep_fn: Sleep,
) -> IndeterminateRecoveryDecision
where
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>),
    Now: FnMut() -> std::time::Instant,
    Sleep: FnMut(std::time::Duration),
{
    let role = match outcome {
        IndeterminateAxOutcome::AxTimeout { role, .. }
        | IndeterminateAxOutcome::OutcomeUnknown { role, .. } => *role,
    };

    let current_topology = capture_display_topology_fingerprint(current_displays);
    if let DisplayTopologyChange::Invalidated { reason } =
        compare_display_topology(expected_topology, &current_topology)
    {
        return IndeterminateRecoveryDecision::AbortRequireRepreflight {
            role,
            reason,
            allow_ax_retry: false,
            allow_blind_restore: false,
        };
    }

    let jvm_ok = live_jvm.pid == identity.pid
        && live_jvm.peer_identity.as_ref() == Some(&identity.peer_identity)
        && live_jvm.start_time.as_ref() == Some(&identity.start_time)
        && matches!(live_jvm.liveness, JvmProcessLiveness::Running);
    if !jvm_ok {
        return IndeterminateRecoveryDecision::AbortRequireRepreflight {
            role,
            reason: "JVM exited, crashed, unresponsive, or identity unconfirmed",
            allow_ax_retry: false,
            allow_blind_restore: false,
        };
    }

    let synthetic = DiscoveredWindow {
        window_id: identity.window_id,
        pid: identity.pid,
        owner_name: identity.owner_name.clone(),
        title: Some(identity.title.clone()),
        bounds: original_bounds.clone(),
    };
    let target_bounds = match outcome {
        IndeterminateAxOutcome::AxTimeout {
            intended_target, ..
        }
        | IndeterminateAxOutcome::OutcomeUnknown {
            intended_target, ..
        } => intended_target.clone(),
    };
    let Ok(snap) = WindowSnapshot::new(&synthetic, target_bounds.clone()).map(|s| {
        s.with_peer_identity(identity.peer_identity.clone())
            .with_start_time(identity.start_time.clone())
    }) else {
        return IndeterminateRecoveryDecision::AbortRequireRepreflight {
            role,
            reason: "invalid bounds for read-only evidence snapshot",
            allow_ax_retry: false,
            allow_blind_restore: false,
        };
    };

    match assess_window_server_geometry(
        &snap,
        &target_bounds,
        settle_config,
        discover,
        check_process,
        now_fn,
        sleep_fn,
    ) {
        WindowServerGeometryAssessment::GeometryStable { bounds, .. } => {
            if bounds_within_tolerance(&bounds, original_bounds, settle_config.tolerance) {
                IndeterminateRecoveryDecision::ConfirmedAtOriginalNoRestore {
                    role,
                    observed: bounds,
                }
            } else {
                IndeterminateRecoveryDecision::SafeRollbackCandidate {
                    role,
                    observed: bounds,
                }
            }
        }
        WindowServerGeometryAssessment::GeometryDrifted { observed, .. } => {
            if bounds_within_tolerance(&observed, original_bounds, settle_config.tolerance) {
                IndeterminateRecoveryDecision::ConfirmedAtOriginalNoRestore { role, observed }
            } else {
                IndeterminateRecoveryDecision::SafeRollbackCandidate { role, observed }
            }
        }
        WindowServerGeometryAssessment::GeometryIndeterminate { reason, .. } => {
            IndeterminateRecoveryDecision::AbortRequireRepreflight {
                role,
                reason,
                allow_ax_retry: false,
                allow_blind_restore: false,
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayStatus {
    Active,
    ExitedUnexpectedly,
    CleanupFailed { reason: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelStatus {
    Healthy,
    AbnormalExit { reason: &'static str },
}

#[derive(Debug, Clone, PartialEq)]
pub enum SystemConsistencyState {
    ConsistentWithRustState,
    DivergedFromRustState {
        role: DualWindowRole,
        rust_expected: WindowBounds,
        os_observed: WindowBounds,
    },
    OverlayExited {
        overlay_cleaned_up: bool,
    },
    RustKernelExited,
    MinecraftJvmExited {
        role: DualWindowRole,
        liveness: JvmProcessLiveness,
    },
    RecoveryOutcomeUnknown {
        reason: &'static str,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemRecoveryReport {
    pub consistency: SystemConsistencyState,
    pub final_tx_state: DualWindowTransactionState,
    pub overlay_cleanup_attempted: bool,
    pub overlay_cleaned_up: bool,
    pub minecraft_windows_restored: bool,
    pub requires_repreflight: bool,
    pub transaction_ready: bool,
    pub prohibited_actions_blocked: Vec<&'static str>,
}

/// Evaluates system-level Rust / OS / Overlay / Kernel consistency and produces a
/// fail-closed recovery report. Overlay cleanup and Minecraft window restoration
/// are tracked strictly separately.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_system_recovery(
    plan: &DualWindowTransactionPlan,
    rust_expected_frames: &DualWindowFrames,
    os_observed_frames: Option<&DualWindowFrames>,
    fabric_jvm: &JvmLifecycleSnapshot,
    neoforge_jvm: &JvmLifecycleSnapshot,
    expected_topology: &DisplayTopologyFingerprint,
    current_displays: &[DisplayGeometry],
    overlay_status: &OverlayStatus,
    kernel_status: &KernelStatus,
    indeterminate_outcome: Option<&IndeterminateAxOutcome>,
    cleanup_overlay: impl FnOnce() -> Result<(), &'static str>,
) -> SystemRecoveryReport {
    let mut blocked = vec![
        "real_ax_mutation_disabled",
        "blind_ax_retry_prohibited",
        "overlay_exit_not_window_restored",
    ];

    let mut overlay_cleanup_attempted = false;
    let mut overlay_cleaned_up = matches!(overlay_status, OverlayStatus::Active);
    if !matches!(overlay_status, OverlayStatus::Active) {
        overlay_cleanup_attempted = true;
        overlay_cleaned_up = cleanup_overlay().is_ok();
    }

    if let KernelStatus::AbnormalExit { .. } = kernel_status {
        blocked.push("kernel_exit_fail_closed");
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::RustKernelExited,
            final_tx_state: DualWindowTransactionState::Aborted,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    }

    if let JvmLifecycleOutcome::Aborted { role, liveness, .. } = evaluate_dual_jvm_lifecycle(
        &plan.fabric_identity,
        &plan.neoforge_identity,
        fabric_jvm,
        neoforge_jvm,
    ) {
        blocked.push("jvm_unhealthy_no_advance_no_blind_restore");
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::MinecraftJvmExited { role, liveness },
            final_tx_state: DualWindowTransactionState::Aborted,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    }

    let current_topology = capture_display_topology_fingerprint(current_displays);
    if let DisplayTopologyChange::Invalidated { reason } =
        compare_display_topology(expected_topology, &current_topology)
    {
        blocked.push("display_topology_invalidated_plan");
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::RecoveryOutcomeUnknown { reason },
            final_tx_state: DualWindowTransactionState::Aborted,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    }

    if let Some(outcome) = indeterminate_outcome {
        let reason = match outcome {
            IndeterminateAxOutcome::AxTimeout { .. } => "AX operation timed out; outcome unknown",
            IndeterminateAxOutcome::OutcomeUnknown { reason, .. } => reason,
        };
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::RecoveryOutcomeUnknown { reason },
            final_tx_state: DualWindowTransactionState::RollbackIncomplete,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    }

    let Some(os_frames) = os_observed_frames else {
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::RecoveryOutcomeUnknown {
                reason: "OS geometry unavailable",
            },
            final_tx_state: DualWindowTransactionState::RollbackIncomplete,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    };

    if !bounds_within_tolerance(
        &os_frames.fabric,
        &rust_expected_frames.fabric,
        GEOMETRY_TOLERANCE,
    ) {
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::DivergedFromRustState {
                role: DualWindowRole::FabricAuthoritative,
                rust_expected: rust_expected_frames.fabric.clone(),
                os_observed: os_frames.fabric.clone(),
            },
            final_tx_state: DualWindowTransactionState::RollbackIncomplete,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    }

    if !bounds_within_tolerance(
        &os_frames.neoforge,
        &rust_expected_frames.neoforge,
        GEOMETRY_TOLERANCE,
    ) {
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::DivergedFromRustState {
                role: DualWindowRole::NeoForgeVisualDelegate,
                rust_expected: rust_expected_frames.neoforge.clone(),
                os_observed: os_frames.neoforge.clone(),
            },
            final_tx_state: DualWindowTransactionState::RollbackIncomplete,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    }

    if !matches!(overlay_status, OverlayStatus::Active) {
        return SystemRecoveryReport {
            consistency: SystemConsistencyState::OverlayExited { overlay_cleaned_up },
            final_tx_state: DualWindowTransactionState::Aborted,
            overlay_cleanup_attempted,
            overlay_cleaned_up,
            minecraft_windows_restored: false,
            requires_repreflight: true,
            transaction_ready: false,
            prohibited_actions_blocked: blocked,
        };
    }

    let at_original = bounds_within_tolerance(
        &os_frames.fabric,
        &plan.original_frames.fabric,
        GEOMETRY_TOLERANCE,
    ) && bounds_within_tolerance(
        &os_frames.neoforge,
        &plan.original_frames.neoforge,
        GEOMETRY_TOLERANCE,
    );

    SystemRecoveryReport {
        consistency: SystemConsistencyState::ConsistentWithRustState,
        final_tx_state: if at_original {
            DualWindowTransactionState::RolledBack
        } else {
            DualWindowTransactionState::Planned
        },
        overlay_cleanup_attempted,
        overlay_cleaned_up,
        minecraft_windows_restored: at_original,
        requires_repreflight: false,
        transaction_ready: false,
        prohibited_actions_blocked: blocked,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DualWindowFault {
    None,
    FabricApplyFail,
    FabricVerifyFail,
    NeoForgeApplyFail,
    NeoForgeVerifyFail,
    NeoForgePartialMutate(WindowBounds),
    FabricRollbackFail,
    NeoForgeRollbackFail,
    BothRollbackFail,
    IdentityChangedDuringRollback { role: DualWindowRole },
    OriginalVerifyFailAfterRollback { role: DualWindowRole },
    InconsistentFinalState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DualWindowSimulationStage {
    PreflightRevalidation,
    FabricApply,
    FabricVerify,
    NeoForgeApply,
    NeoForgeVerify,
    DualVerify,
    NeoForgeRollback,
    NeoForgeRollbackVerify,
    FabricRollback,
    FabricRollbackVerify,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulatedStepOutcome {
    pub role: DualWindowRole,
    pub window_id: u32,
    pub stage: DualWindowSimulationStage,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DualWindowSimulationReport {
    pub state: DualWindowTransactionState,
    pub transaction_ready: bool,
    pub applied_roles: Vec<DualWindowRole>,
    pub rolled_back_roles: Vec<DualWindowRole>,
    pub rollback_failures: Vec<SimulatedStepOutcome>,
    pub final_frames: DualWindowFrames,
    pub failure_stage: Option<DualWindowSimulationStage>,
    pub failure_reason: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DualWindowSimulationError {
    InvalidPlan(&'static str),
    PreflightExpired {
        role: DualWindowRole,
        reason: &'static str,
    },
}

fn validate_plan_against_memory(
    id: &VerifiedWindowIdentity,
    expected_bounds: &WindowBounds,
    current_windows: &[DiscoveredWindow],
    current_processes: &[(u32, PeerIdentity, ProcessStartTime)],
) -> Result<DiscoveredWindow, DualWindowSimulationError> {
    let mut matches = current_windows.iter().filter(|w| w.window_id == id.window_id);
    let Some(win) = matches.next() else {
        return Err(DualWindowSimulationError::PreflightExpired {
            role: id.role,
            reason: "window_id missing",
        });
    };
    if matches.next().is_some() {
        return Err(DualWindowSimulationError::PreflightExpired {
            role: id.role,
            reason: "duplicate window_id",
        });
    }
    if win.pid != id.pid || win.owner_name != id.owner_name || win.title.as_deref() != Some(id.title.as_str()) {
        return Err(DualWindowSimulationError::PreflightExpired {
            role: id.role,
            reason: "window identity changed",
        });
    }
    let Some((_, peer_id, start_time)) = current_processes.iter().find(|(p, _, _)| *p == id.pid) else {
        return Err(DualWindowSimulationError::PreflightExpired {
            role: id.role,
            reason: "process identity missing",
        });
    };
    if peer_id != &id.peer_identity || start_time != &id.start_time {
        return Err(DualWindowSimulationError::PreflightExpired {
            role: id.role,
            reason: "process identity/start_time changed",
        });
    }
    if !bounds_within_tolerance(&win.bounds, expected_bounds, GEOMETRY_TOLERANCE) {
        return Err(DualWindowSimulationError::PreflightExpired {
            role: id.role,
            reason: "original geometry drifted",
        });
    }
    Ok(win.clone())
}

/// Pure in-memory dual-window transaction simulator with fault injection and reverse rollback.
/// Never calls macOS AX, CoreGraphics, or any real window mutation API. `transaction_ready` is always `false`.
pub fn simulate_dual_window_transaction(
    plan: &DualWindowTransactionPlan,
    current_windows: &[DiscoveredWindow],
    current_processes: &[(u32, PeerIdentity, ProcessStartTime)],
    fault: DualWindowFault,
) -> Result<DualWindowSimulationReport, DualWindowSimulationError> {
    if plan.transaction_ready || !plan.preflight_verified || plan.state != DualWindowTransactionState::Planned {
        return Err(DualWindowSimulationError::InvalidPlan(
            "plan must be Planned, preflight_verified=true, and transaction_ready=false",
        ));
    }
    if plan.apply_steps.len() != 2 || plan.rollback_steps.len() != 2 {
        return Err(DualWindowSimulationError::InvalidPlan(
            "plan must contain exactly 2 apply steps and 2 rollback steps",
        ));
    }

    let mut sim_fabric = validate_plan_against_memory(
        &plan.fabric_identity,
        &plan.original_frames.fabric,
        current_windows,
        current_processes,
    )?;
    let mut sim_neoforge = validate_plan_against_memory(
        &plan.neoforge_identity,
        &plan.original_frames.neoforge,
        current_windows,
        current_processes,
    )?;

    let mut applied_roles: Vec<DualWindowRole> = Vec::new();
    let mut neoforge_partially_mutated = false;
    let mut failure: Option<(DualWindowSimulationStage, String)> = None;

    // 1. Apply Fabric (simulated)
    if matches!(fault, DualWindowFault::FabricApplyFail) {
        failure = Some((
            DualWindowSimulationStage::FabricApply,
            "simulated Fabric apply failure".to_owned(),
        ));
    } else {
        sim_fabric.bounds = plan.target_frames.fabric.clone();
        applied_roles.push(DualWindowRole::FabricAuthoritative);

        // 2. Verify Fabric target
        if matches!(fault, DualWindowFault::FabricVerifyFail) {
            failure = Some((
                DualWindowSimulationStage::FabricVerify,
                "simulated Fabric target verify failure".to_owned(),
            ));
        }
    }

    // 3. Apply NeoForge (simulated) if Fabric succeeded
    if failure.is_none() {
        match &fault {
            DualWindowFault::NeoForgeApplyFail => {
                failure = Some((
                    DualWindowSimulationStage::NeoForgeApply,
                    "simulated NeoForge apply failure".to_owned(),
                ));
            }
            DualWindowFault::NeoForgePartialMutate(partial_bounds) => {
                sim_neoforge.bounds = partial_bounds.clone();
                neoforge_partially_mutated = true;
                failure = Some((
                    DualWindowSimulationStage::NeoForgeApply,
                    "simulated NeoForge partial mutation failure".to_owned(),
                ));
            }
            _ => {
                sim_neoforge.bounds = plan.target_frames.neoforge.clone();
                applied_roles.push(DualWindowRole::NeoForgeVisualDelegate);

                // 4. Verify NeoForge target
                if matches!(fault, DualWindowFault::NeoForgeVerifyFail) {
                    failure = Some((
                        DualWindowSimulationStage::NeoForgeVerify,
                        "simulated NeoForge target verify failure".to_owned(),
                    ));
                }
            }
        }
    }

    // 5. Verify both windows together (DualVerify)
    if failure.is_none() {
        let inconsistent = matches!(fault, DualWindowFault::InconsistentFinalState)
            || !bounds_within_tolerance(
                &sim_fabric.bounds,
                &plan.target_frames.fabric,
                GEOMETRY_TOLERANCE,
            )
            || !bounds_within_tolerance(
                &sim_neoforge.bounds,
                &plan.target_frames.neoforge,
                GEOMETRY_TOLERANCE,
            );
        if inconsistent {
            failure = Some((
                DualWindowSimulationStage::DualVerify,
                "simulated dual-window state inconsistency".to_owned(),
            ));
        }
    }

    // If no forward failure occurred, check if a rollback-only fault was injected for testing:
    // rollback-only faults force a post-dual-verify rollback simulation so rollback failure paths are testable.
    if failure.is_none()
        && matches!(
            fault,
            DualWindowFault::FabricRollbackFail
                | DualWindowFault::NeoForgeRollbackFail
                | DualWindowFault::BothRollbackFail
                | DualWindowFault::IdentityChangedDuringRollback { .. }
                | DualWindowFault::OriginalVerifyFailAfterRollback { .. }
        )
    {
        failure = Some((
            DualWindowSimulationStage::DualVerify,
            "injected failure to exercise reverse rollback".to_owned(),
        ));
    }

    if let Some((failure_stage, failure_reason)) = failure {
        if applied_roles.is_empty() && !neoforge_partially_mutated {
            return Ok(DualWindowSimulationReport {
                state: DualWindowTransactionState::Aborted,
                transaction_ready: false,
                applied_roles,
                rolled_back_roles: Vec::new(),
                rollback_failures: Vec::new(),
                final_frames: DualWindowFrames {
                    fabric: sim_fabric.bounds,
                    neoforge: sim_neoforge.bounds,
                },
                failure_stage: Some(failure_stage),
                failure_reason: Some(failure_reason),
                notes: vec!["aborted before any simulated mutation; transaction_ready=false".to_owned()],
            });
        }

        // Reverse rollback: NeoForge first, then Fabric (only for applied or partially mutated steps).
        let mut rolled_back_roles = Vec::new();
        let mut rollback_failures = Vec::new();

        for step in &plan.rollback_steps {
            let needs_rollback = applied_roles.contains(&step.role)
                || (step.role == DualWindowRole::NeoForgeVisualDelegate && neoforge_partially_mutated);
            if !needs_rollback {
                continue;
            }

            let (rb_stage, verify_stage) = match step.role {
                DualWindowRole::NeoForgeVisualDelegate => (
                    DualWindowSimulationStage::NeoForgeRollback,
                    DualWindowSimulationStage::NeoForgeRollbackVerify,
                ),
                DualWindowRole::FabricAuthoritative => (
                    DualWindowSimulationStage::FabricRollback,
                    DualWindowSimulationStage::FabricRollbackVerify,
                ),
            };

            if matches!(
                fault,
                DualWindowFault::IdentityChangedDuringRollback { role } if role == step.role
            ) {
                rollback_failures.push(SimulatedStepOutcome {
                    role: step.role,
                    window_id: step.window_id,
                    stage: rb_stage,
                    reason: "identity changed during rollback; refused to send restore command".to_owned(),
                });
                continue;
            }

            let fail_this_rb = matches!(
                (&fault, step.role),
                (DualWindowFault::FabricRollbackFail, DualWindowRole::FabricAuthoritative)
                    | (DualWindowFault::NeoForgeRollbackFail, DualWindowRole::NeoForgeVisualDelegate)
                    | (DualWindowFault::BothRollbackFail, _)
            );
            if fail_this_rb {
                rollback_failures.push(SimulatedStepOutcome {
                    role: step.role,
                    window_id: step.window_id,
                    stage: rb_stage,
                    reason: "simulated rollback mutation failed".to_owned(),
                });
                continue;
            }

            let sim_win = match step.role {
                DualWindowRole::FabricAuthoritative => &mut sim_fabric,
                DualWindowRole::NeoForgeVisualDelegate => &mut sim_neoforge,
            };
            sim_win.bounds = step.to_bounds.clone();

            let fail_verify = matches!(
                fault,
                DualWindowFault::OriginalVerifyFailAfterRollback { role } if role == step.role
            ) || !bounds_within_tolerance(
                &sim_win.bounds,
                &step.to_bounds,
                GEOMETRY_TOLERANCE,
            );

            if fail_verify {
                rollback_failures.push(SimulatedStepOutcome {
                    role: step.role,
                    window_id: step.window_id,
                    stage: verify_stage,
                    reason: "original geometry verification failed after rollback".to_owned(),
                });
                continue;
            }

            rolled_back_roles.push(step.role);
        }

        let final_state = if rollback_failures.is_empty() {
            DualWindowTransactionState::RolledBack
        } else {
            DualWindowTransactionState::RollbackIncomplete
        };

        return Ok(DualWindowSimulationReport {
            state: final_state,
            transaction_ready: false,
            applied_roles,
            rolled_back_roles,
            rollback_failures,
            final_frames: DualWindowFrames {
                fabric: sim_fabric.bounds,
                neoforge: sim_neoforge.bounds,
            },
            failure_stage: Some(failure_stage),
            failure_reason: Some(failure_reason),
            notes: vec!["pure in-memory rollback simulation; transaction_ready=false".to_owned()],
        });
    }

    Ok(DualWindowSimulationReport {
        state: DualWindowTransactionState::Committed,
        transaction_ready: false,
        applied_roles,
        rolled_back_roles: Vec::new(),
        rollback_failures: Vec::new(),
        final_frames: DualWindowFrames {
            fabric: sim_fabric.bounds,
            neoforge: sim_neoforge.bounds,
        },
        failure_stage: None,
        failure_reason: None,
        notes: vec!["simulated commit only; real OS execution remains disabled (transaction_ready=false)".to_owned()],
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
            SingleWindowAxError::Adapter(WindowAdapterError::Settle(
                WindowSettleError::UnexpectedSettledGeometry(_)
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

    fn test_identity(pid: u32, token_word: u32) -> PeerIdentity {
        PeerIdentity {
            pid,
            pid_version: 42,
            audit_token: [token_word, 9, 0, 0, 0, 0, 0, 0],
        }
    }

    fn test_start_time(sec: u64) -> ProcessStartTime {
        ProcessStartTime {
            seconds: sec,
            microseconds: 0,
        }
    }

    fn test_snapshot_with_full_identity() -> WindowSnapshot {
        WindowSnapshot::new(&window(1), bounds(20.0, 484.0, 700.0, 900.0))
            .unwrap()
            .with_peer_identity(test_identity(457, 7))
            .with_start_time(test_start_time(1_700_000_000))
    }

    // 1. AX 回读成功、CGWindowList 延迟更新，最终 Target
    #[test]
    fn settle_succeeds_after_cgwindowlist_lag_to_target() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let mut w_target = window(1);
        w_target.bounds = snap.target_bounds.clone();

        let seq = [w_orig.clone(), w_orig, w_target.clone(), w_target];
        let idx = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let report = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || {
                let mut i = idx.borrow_mut();
                let item = seq[*i].clone();
                *i += 1;
                Ok::<_, &'static str>(vec![item])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .expect("should settle to target after lag");

        assert_eq!(report.samples, 4);
        assert_eq!(report.elapsed_ms, 75);
        assert!(report.identity_verified);
        assert_eq!(report.window.bounds, snap.target_bounds);
    }

    // 2. CGWindowList 始终停留在 Original
    #[test]
    fn settle_reports_window_server_settle_timeout_when_stuck_at_original() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![w_orig.clone()]),
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        match err {
            WindowSettleError::WindowServerSettleTimeout(diag) => {
                assert_eq!(diag.expected, snap.target_bounds);
                assert_eq!(diag.actual, Some(snap.original_bounds.clone()));
                assert_eq!(diag.original, snap.original_bounds);
                assert!(diag.elapsed_ms >= 500);
                assert!(diag.samples >= 2);
                assert!(diag.identity_verified);
            }
            other => panic!("expected WindowServerSettleTimeout, got {other:?}"),
        }
    }

    // 3. CGWindowList 更新到非预期位置
    #[test]
    fn settle_reports_unexpected_settled_geometry() {
        let snap = test_snapshot_with_full_identity();
        let mut w_other = window(1);
        w_other.bounds = bounds(400.0, 400.0, 700.0, 900.0);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![w_other.clone()]),
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        match err {
            WindowSettleError::UnexpectedSettledGeometry(diag) => {
                assert_eq!(diag.expected, snap.target_bounds);
                assert_eq!(diag.actual, Some(w_other.bounds));
                assert_eq!(diag.original, snap.original_bounds);
                assert!(diag.identity_verified);
            }
            other => panic!("expected UnexpectedSettledGeometry, got {other:?}"),
        }
    }

    // 4. 几何持续振荡直到超时
    #[test]
    fn settle_reports_window_server_geometry_unstable_when_oscillating() {
        let snap = test_snapshot_with_full_identity();
        let mut w_a = window(1);
        w_a.bounds = bounds(10.0, 464.0, 700.0, 900.0);
        let mut w_b = window(1);
        w_b.bounds = bounds(300.0, 464.0, 700.0, 900.0);
        let toggle = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || {
                let mut t = toggle.borrow_mut();
                *t += 1;
                Ok::<_, &'static str>(vec![if *t % 2 == 0 {
                    w_a.clone()
                } else {
                    w_b.clone()
                }])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        match err {
            WindowSettleError::WindowServerGeometryUnstable(diag) => {
                assert!(diag.identity_verified);
                assert!(diag.elapsed_ms >= 500);
            }
            other => panic!("expected WindowServerGeometryUnstable, got {other:?}"),
        }
    }

    // 5. 轮询过程中 PID 变化
    #[test]
    fn settle_rejects_pid_change_during_poll() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let mut w_other_pid = window(1);
        w_other_pid.pid = 999;
        let poll = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || {
                let mut p = poll.borrow_mut();
                *p += 1;
                Ok::<_, &'static str>(vec![if *p == 1 {
                    w_orig.clone()
                } else {
                    w_other_pid.clone()
                }])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            WindowSettleError::WindowIdentityChanged {
                reason: "PID",
                diagnostic: WindowSettleDiagnostic {
                    identity_verified: false,
                    samples: 2,
                    ..
                }
            }
        ));
    }

    // 6. audit token 变化
    #[test]
    fn settle_rejects_audit_token_change_during_poll() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let poll = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![w_orig.clone()]),
            |pid| {
                let mut p = poll.borrow_mut();
                *p += 1;
                let token = if *p == 1 { 7 } else { 99 };
                (Some(test_identity(pid, token)), Some(test_start_time(1_700_000_000)))
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            WindowSettleError::WindowIdentityChanged {
                reason: "peer audit_token/pid_version",
                diagnostic: WindowSettleDiagnostic {
                    identity_verified: false,
                    samples: 2,
                    ..
                }
            }
        ));
    }

    // 7. Process start time 变化
    #[test]
    fn settle_rejects_start_time_change_during_poll() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let poll = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![w_orig.clone()]),
            |pid| {
                let mut p = poll.borrow_mut();
                *p += 1;
                let st = if *p == 1 { 1_700_000_000 } else { 1_700_000_999 };
                (Some(test_identity(pid, 7)), Some(test_start_time(st)))
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            WindowSettleError::WindowIdentityChanged {
                reason: "process start_time",
                diagnostic: WindowSettleDiagnostic {
                    identity_verified: false,
                    samples: 2,
                    ..
                }
            }
        ));
    }

    // 8. Window ID 消失
    #[test]
    fn settle_rejects_window_disappeared_during_poll() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let poll = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || {
                let mut p = poll.borrow_mut();
                *p += 1;
                if *p == 1 {
                    Ok::<_, &'static str>(vec![w_orig.clone()])
                } else {
                    Ok(vec![])
                }
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            WindowSettleError::WindowDisappeared(WindowSettleDiagnostic {
                identity_verified: false,
                samples: 2,
                ..
            })
        ));
    }

    // 9. 回滚期间出现 WindowServer 延迟
    #[test]
    fn rollback_succeeds_with_window_server_lag() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let mut w_target = window(1);
        w_target.bounds = snap.target_bounds.clone();

        let state = RefCell::new(w_orig.clone());
        let lag_countdown = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let report = execute_single_window_ax_with_settle(
            &[snap.clone()],
            true,
            WindowSettleConfig::default(),
            || {
                let mut rem = lag_countdown.borrow_mut();
                if *rem > 0 {
                    *rem -= 1;
                    // Return stale Target during rollback lag before WindowServer catches up.
                    return Ok::<_, &'static str>(vec![w_target.clone()]);
                }
                Ok(vec![state.borrow().clone()])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            |_, _, new_bounds| {
                state.borrow_mut().bounds = new_bounds.clone();
                if geometries_identical(new_bounds, &snap.original_bounds) {
                    *lag_countdown.borrow_mut() = 2;
                }
                Ok::<(), &'static str>(())
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .expect("rollback should succeed despite WindowServer lag");

        assert!(report.rolled_back);
        assert!(report.post_rollback_verified);
        assert_eq!(report.final_bounds, snap.original_bounds);
    }

    // 10. 回滚后稳定恢复 Original（含前向与回滚双阶段延迟）
    #[test]
    fn roundtrip_settles_target_and_restores_original_with_lag() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let mut w_target = window(1);
        w_target.bounds = snap.target_bounds.clone();

        let state = RefCell::new(w_orig.clone());
        let stale_override: RefCell<Option<(DiscoveredWindow, usize)>> = RefCell::new(None);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let report = execute_single_window_ax_with_settle(
            &[snap.clone()],
            true,
            WindowSettleConfig::default(),
            || {
                let mut ov = stale_override.borrow_mut();
                if let Some((stale_win, rem)) = ov.as_mut() {
                    if *rem > 0 {
                        *rem -= 1;
                        return Ok::<_, &'static str>(vec![stale_win.clone()]);
                    }
                }
                Ok(vec![state.borrow().clone()])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            |_, _, new_bounds| {
                if geometries_identical(new_bounds, &snap.target_bounds) {
                    *stale_override.borrow_mut() = Some((w_orig.clone(), 2));
                } else {
                    *stale_override.borrow_mut() = Some((w_target.clone(), 2));
                }
                state.borrow_mut().bounds = new_bounds.clone();
                Ok::<(), &'static str>(())
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .expect("roundtrip should settle target and restore original with lag");

        assert!(report.applied);
        assert!(report.post_apply_verified);
        assert!(report.rolled_back);
        assert!(report.post_rollback_verified);
        assert_eq!(report.final_bounds, snap.original_bounds);
    }

    // 11. 回滚期间身份变化，禁止继续发送 AX 命令
    #[test]
    fn rollback_stops_without_sending_ax_when_identity_changes() {
        let snap = test_snapshot_with_full_identity();
        let mut w_target = window(1);
        w_target.bounds = snap.target_bounds.clone();

        let state = RefCell::new(window(1));
        let set_calls = RefCell::new(0usize);
        let current_token = RefCell::new(7u32);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = execute_single_window_ax_with_settle(
            &[snap.clone()],
            true,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![state.borrow().clone()]),
            |pid| {
                (
                    Some(test_identity(pid, *current_token.borrow())),
                    Some(test_start_time(1_700_000_000)),
                )
            },
            |_, _, new_bounds| {
                *set_calls.borrow_mut() += 1;
                state.borrow_mut().bounds = new_bounds.clone();
                // Simulate process identity changing right after forward apply succeeds.
                *current_token.borrow_mut() = 88;
                Ok::<(), &'static str>(())
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        // Only 1 forward set_bounds call; identity change during post-apply stops before any rollback AX call.
        assert_eq!(*set_calls.borrow(), 1);
        assert!(matches!(
            err,
            SingleWindowAxError::Adapter(WindowAdapterError::Settle(
                WindowSettleError::WindowIdentityChanged {
                    reason: "peer audit_token/pid_version",
                    ..
                }
            ))
        ));
    }

    // 12. 超时与回滚失败能够分别报告
    #[test]
    fn timeout_and_rollback_failure_reported_separately() {
        let snap = test_snapshot_with_full_identity();
        let mut w_wrong = window(1);
        w_wrong.bounds = bounds(450.0, 450.0, 700.0, 900.0);
        let state = RefCell::new(window(1));
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = execute_single_window_ax_with_settle(
            &[snap.clone()],
            false,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![state.borrow().clone()]),
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            |_, _, new_bounds| {
                if geometries_identical(new_bounds, &snap.target_bounds) {
                    state.borrow_mut().bounds = w_wrong.bounds.clone();
                    Ok(())
                } else {
                    Err("rollback_ax_rejected")
                }
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            SingleWindowAxError::RollbackFailed {
                apply_error: WindowAdapterError::Settle(
                    WindowSettleError::UnexpectedSettledGeometry(_)
                ),
                rollback_error: WindowAdapterError::Setter("rollback_ax_rejected"),
            }
        ));
    }

    // 13. 验证修复回滚短路：单次陈旧 Original 读数不会跳过恢复
    #[test]
    fn rollback_does_not_short_circuit_on_single_stale_original_sample() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let mut w_target = window(1);
        w_target.bounds = snap.target_bounds.clone();

        // Forward apply fails with an error after partially moving to Target,
        // while the very first rollback discover() returns a single stale Original sample
        // followed by Target on subsequent polls.
        let state = RefCell::new(w_orig.clone());
        let discover_calls = RefCell::new(0usize);
        let set_calls = RefCell::new(Vec::<WindowBounds>::new());
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = execute_single_window_ax_with_settle(
            &[snap.clone()],
            false,
            WindowSettleConfig::default(),
            || {
                let mut c = discover_calls.borrow_mut();
                *c += 1;
                // Call 1: preflight -> Original
                // Call 2: first rollback discover -> single stale Original sample
                // Call 3: second sample during Original settle check -> Target (revealing stale read!)
                if *c == 2 {
                    return Ok::<_, &'static str>(vec![w_orig.clone()]);
                }
                Ok(vec![state.borrow().clone()])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            |_, _, new_bounds| {
                set_calls.borrow_mut().push(new_bounds.clone());
                if geometries_identical(new_bounds, &snap.target_bounds) {
                    state.borrow_mut().bounds = snap.target_bounds.clone();
                    Err("forward_partial_error")
                } else {
                    state.borrow_mut().bounds = snap.original_bounds.clone();
                    Ok(())
                }
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        // Must have called set_bounds twice (forward + rollback) instead of short-circuiting!
        assert_eq!(set_calls.borrow().len(), 2);
        assert_eq!(set_calls.borrow()[1], snap.original_bounds);
        assert_eq!(state.borrow().bounds, snap.original_bounds);
        assert_eq!(
            err,
            SingleWindowAxError::Adapter(WindowAdapterError::Setter("forward_partial_error"))
        );
    }

    // 14. 严格 deadline 检查：最后一次 sleep 达到/跨越 500 ms 后不再执行额外 discover 或身份检查
    #[test]
    fn settle_enforces_strict_deadline_without_polling_past_timeout() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
        let discover_calls = RefCell::new(0usize);
        let process_calls = RefCell::new(0usize);

        let cfg = WindowSettleConfig {
            poll_interval: std::time::Duration::from_millis(40),
            timeout: std::time::Duration::from_millis(100),
            tolerance: GEOMETRY_TOLERANCE,
            consecutive_matching: 2,
        };

        let err = wait_for_window_geometry_settle_with_clock(
            &snap,
            &snap.target_bounds,
            cfg,
            || {
                *discover_calls.borrow_mut() += 1;
                assert!(
                    elapsed.get() < cfg.timeout,
                    "discover must never be called at or past deadline: elapsed={:?}",
                    elapsed.get()
                );
                Ok::<_, &'static str>(vec![w_orig.clone()])
            },
            |pid| {
                *process_calls.borrow_mut() += 1;
                (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000)))
            },
            || base + elapsed.get(),
            |d| {
                assert!(
                    elapsed.get() + d <= cfg.timeout,
                    "sleep must clamp to deadline: elapsed={:?} + d={:?}",
                    elapsed.get(),
                    d
                );
                elapsed.set(elapsed.get() + d);
            },
        )
        .unwrap_err();

        // t=0 (sample 1), sleep 40 -> t=40 (sample 2), sleep 40 -> t=80 (sample 3), sleep 20 -> t=100 (break).
        assert_eq!(*discover_calls.borrow(), 3);
        assert_eq!(*process_calls.borrow(), 3);
        assert!(matches!(
            err,
            WindowSettleError::WindowServerSettleTimeout(WindowSettleDiagnostic {
                elapsed_ms: 100,
                samples: 3,
                identity_verified: true,
                ..
            })
        ));
    }

    fn dual_displays() -> Vec<DisplayGeometry> {
        vec![DisplayGeometry {
            display_id: 1,
            bounds: bounds(0.0, 0.0, 1470.0, 956.0),
            pixel_width: 2940,
            pixel_height: 1912,
            cg_pixel_width: 2940,
            cg_pixel_height: 1912,
            scale_x: 2.0,
            scale_y: 2.0,
            is_main: true,
            is_builtin: true,
            rotation_degrees: 0.0,
        }]
    }

    fn dual_windows() -> (DiscoveredWindow, DiscoveredWindow) {
        let fabric = DiscoveredWindow {
            window_id: 25401,
            pid: 5962,
            owner_name: Some("java".to_owned()),
            title: Some("Minecraft* 1.21.4 (Fabric)".to_owned()),
            bounds: bounds(-1.0, 465.0, 735.0, 431.0),
        };
        let neoforge = DiscoveredWindow {
            window_id: 25383,
            pid: 6169,
            owner_name: Some("java".to_owned()),
            title: Some("Minecraft* 1.21.4 (NeoForge)".to_owned()),
            bounds: bounds(0.0, 33.0, 735.0, 431.0),
        };
        (fabric, neoforge)
    }

    fn dual_request() -> DualWindowPreflightRequest {
        DualWindowPreflightRequest {
            fabric: DualWindowCandidate {
                role: DualWindowRole::FabricAuthoritative,
                loader: "fabric".to_owned(),
                expected_window_id: 25401,
                expected_pid: 5962,
                expected_identity: Some(test_identity(5962, 11)),
                expected_start_time: Some(test_start_time(1_700_000_100)),
                expected_owner: Some("java".to_owned()),
                expected_title: Some("Minecraft* 1.21.4 (Fabric)".to_owned()),
            },
            neoforge: DualWindowCandidate {
                role: DualWindowRole::NeoForgeVisualDelegate,
                loader: "neoforge".to_owned(),
                expected_window_id: 25383,
                expected_pid: 6169,
                expected_identity: Some(test_identity(6169, 22)),
                expected_start_time: Some(test_start_time(1_700_000_200)),
                expected_owner: Some("java".to_owned()),
                expected_title: Some("Minecraft* 1.21.4 (NeoForge)".to_owned()),
            },
            display_id: Some(1),
            direction: LayoutDirection::Overlap,
            constraints: LayoutConstraints::default(),
            stability_config: GeometryStabilityConfig {
                required_consecutive: 3,
                sample_interval: std::time::Duration::from_millis(20),
                timeout: std::time::Duration::from_millis(200),
                tolerance: GEOMETRY_TOLERANCE,
            },
        }
    }

    fn dual_process_check(pid: u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>) {
        match pid {
            5962 => (
                Some(test_identity(5962, 11)),
                Some(test_start_time(1_700_000_100)),
            ),
            6169 => (
                Some(test_identity(6169, 22)),
                Some(test_start_time(1_700_000_200)),
            ),
            _ => (None, None),
        }
    }

    #[test]
    fn preflight_succeeds_for_valid_dual_windows_with_transaction_ready_false() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let report = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .expect("valid dual windows should pass read-only preflight");

        assert!(report.identity_verified);
        assert!(report.geometry_stable);
        assert!(report.layout_valid);
        assert!(!report.transaction_ready);
        assert_eq!(report.fabric_identity.role, DualWindowRole::FabricAuthoritative);
        assert_eq!(report.neoforge_identity.role, DualWindowRole::NeoForgeVisualDelegate);
        assert_eq!(report.original_frames.fabric, f.bounds);
        assert_eq!(report.original_frames.neoforge, n.bounds);
        assert_eq!(report.display_topology.target_display_id, 1);
    }

    // 1. Fabric 窗口消失
    #[test]
    fn preflight_rejects_fabric_window_disappeared() {
        let req = dual_request();
        let (_, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![n.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::WindowNotFound {
                role: DualWindowRole::FabricAuthoritative,
                window_id: 25401,
            }
        );
    }

    // 2. NeoForge 窗口消失
    #[test]
    fn preflight_rejects_neoforge_window_disappeared() {
        let req = dual_request();
        let (f, _) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::WindowNotFound {
                role: DualWindowRole::NeoForgeVisualDelegate,
                window_id: 25383,
            }
        );
    }

    // 3. PID 重用（PID version 改变）
    #[test]
    fn preflight_rejects_pid_reuse() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            |pid| {
                if pid == 5962 {
                    let mut id = test_identity(5962, 11);
                    id.pid_version = 999; // PID reused
                    (Some(id), Some(test_start_time(1_700_000_100)))
                } else {
                    dual_process_check(pid)
                }
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::IdentityMismatch {
                role: DualWindowRole::FabricAuthoritative,
                reason: "peer audit_token/pid_version",
            }
        );
    }

    // 4. audit token 变化
    #[test]
    fn preflight_rejects_audit_token_change() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            |pid| {
                if pid == 6169 {
                    (Some(test_identity(6169, 99)), Some(test_start_time(1_700_000_200)))
                } else {
                    dual_process_check(pid)
                }
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::IdentityMismatch {
                role: DualWindowRole::NeoForgeVisualDelegate,
                reason: "peer audit_token/pid_version",
            }
        );
    }

    // 5. Process start time 变化
    #[test]
    fn preflight_rejects_start_time_change() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            |pid| {
                if pid == 5962 {
                    (Some(test_identity(5962, 11)), Some(test_start_time(1_700_999_999)))
                } else {
                    dual_process_check(pid)
                }
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::IdentityMismatch {
                role: DualWindowRole::FabricAuthoritative,
                reason: "process start_time",
            }
        );
    }

    // 6. 两个窗口身份交叉 / 角色颠倒
    #[test]
    fn preflight_rejects_crossed_window_identities() {
        let mut req = dual_request();
        // Both candidates point to the same PID/audit_token (crossed identity).
        req.neoforge.expected_pid = 5962;
        req.neoforge.expected_identity = Some(test_identity(5962, 11));
        req.neoforge.expected_start_time = Some(test_start_time(1_700_000_100));

        let (f, mut n) = dual_windows();
        n.pid = 5962;
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::CrossedWindowIdentity {
                reason: "fabric and neoforge share the same PID",
            }
        );

        // Also verify reversed roles are rejected.
        let mut req_rev = dual_request();
        req_rev.fabric.role = DualWindowRole::NeoForgeVisualDelegate;
        let err_rev = build_dual_window_read_only_preflight_with_clock(
            &req_rev,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();
        assert_eq!(err_rev, DualWindowPreflightError::RoleReversed);
    }

    // 7. 重复 Window ID
    #[test]
    fn preflight_rejects_duplicate_window_id() {
        let mut req = dual_request();
        req.neoforge.expected_window_id = req.fabric.expected_window_id;
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::DuplicateWindowId { window_id: 25401 }
        );
    }

    // 8. 几何不稳定
    #[test]
    fn preflight_rejects_unstable_geometry() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let toggle = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || {
                let mut t = toggle.borrow_mut();
                *t += 1;
                let mut f_cur = f.clone();
                if *t % 2 == 0 {
                    f_cur.bounds.x += 30.0;
                }
                Ok::<_, &'static str>(vec![f_cur, n.clone()])
            },
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert!(matches!(
            err,
            DualWindowPreflightError::GeometryUnstable {
                role: DualWindowRole::FabricAuthoritative,
                window_id: 25401,
                ..
            }
        ));
    }

    // 9. 显示器拓扑变化
    #[test]
    fn preflight_rejects_display_topology_change() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let disp_calls = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || {
                let mut c = disp_calls.borrow_mut();
                *c += 1;
                let mut displays = dual_displays();
                if *c >= 2 {
                    displays[0].bounds.width = 1920.0;
                }
                Ok(displays)
            },
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(err, DualWindowPreflightError::DisplayTopologyChanged);
    }

    // 10. 布局越界 / 屏幕空间不足
    #[test]
    fn preflight_rejects_layout_out_of_bounds() {
        let mut req = dual_request();
        req.constraints.min_width = 2000.0; // Exceeds 1470 pt display width
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::DisplayTopologyInvalid(LayoutError::InsufficientDisplaySpace)
        );
    }

    // 11. 单窗口预检成功、另一个窗口预检失败（部分成功不能产生整体预检成功）
    #[test]
    fn preflight_rejects_partial_success_when_one_window_fails() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        // Fabric process identity is complete, NeoForge process identity is missing.
        let result = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            |pid| {
                if pid == 5962 {
                    dual_process_check(pid)
                } else {
                    (None, None)
                }
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );

        assert_eq!(
            result,
            Err(DualWindowPreflightError::IncompleteProcessIdentity {
                role: DualWindowRole::NeoForgeVisualDelegate,
                pid: 6169,
            })
        );
    }

    // 12. 预检期间身份变化
    #[test]
    fn preflight_rejects_identity_change_during_preflight() {
        let req = dual_request();
        let (f, n) = dual_windows();
        let poll = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let err = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            |pid| {
                if pid == 6169 {
                    let mut p = poll.borrow_mut();
                    *p += 1;
                    let tok = if *p <= 1 { 22 } else { 77 };
                    (Some(test_identity(6169, tok)), Some(test_start_time(1_700_000_200)))
                } else {
                    dual_process_check(pid)
                }
            },
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap_err();

        assert_eq!(
            err,
            DualWindowPreflightError::IdentityChangedDuringPreflight {
                role: DualWindowRole::NeoForgeVisualDelegate,
                reason: "peer audit_token/pid_version",
            }
        );
    }

    fn build_valid_b5_plan() -> (
        DualWindowPreflightReport,
        DualWindowTransactionPlan,
        Vec<DiscoveredWindow>,
        Vec<(u32, PeerIdentity, ProcessStartTime)>,
    ) {
        let req = dual_request();
        let (f, n) = dual_windows();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
        let preflight = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![f.clone(), n.clone()]),
            || Ok(dual_displays()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap();
        let plan = build_dual_window_transaction_plan(&preflight).unwrap();
        let procs = vec![
            (5962, test_identity(5962, 11), test_start_time(1_700_000_100)),
            (6169, test_identity(6169, 22), test_start_time(1_700_000_200)),
        ];
        (preflight, plan, vec![f, n], procs)
    }

    #[test]
    fn b5_plan_and_happy_path_simulation_keep_transaction_ready_false() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        assert_eq!(plan.state, DualWindowTransactionState::Planned);
        assert!(!plan.transaction_ready);
        assert_eq!(plan.apply_steps[0].role, DualWindowRole::FabricAuthoritative);
        assert_eq!(plan.apply_steps[1].role, DualWindowRole::NeoForgeVisualDelegate);
        assert_eq!(plan.rollback_steps[0].role, DualWindowRole::NeoForgeVisualDelegate);
        assert_eq!(plan.rollback_steps[1].role, DualWindowRole::FabricAuthoritative);

        let report =
            simulate_dual_window_transaction(&plan, &windows, &procs, DualWindowFault::None)
                .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::Committed);
        assert!(!report.transaction_ready);
        assert_eq!(
            report.applied_roles,
            vec![
                DualWindowRole::FabricAuthoritative,
                DualWindowRole::NeoForgeVisualDelegate
            ]
        );
        assert_eq!(report.final_frames, plan.target_frames);
    }

    #[test]
    fn b5_fabric_apply_fail_does_not_touch_neoforge() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::FabricApplyFail,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::Aborted);
        assert!(!report.transaction_ready);
        assert!(report.applied_roles.is_empty());
        assert_eq!(report.failure_stage, Some(DualWindowSimulationStage::FabricApply));
        assert_eq!(report.final_frames, plan.original_frames);
    }

    #[test]
    fn b5_fabric_verify_fail_rolls_back_fabric_only() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::FabricVerifyFail,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RolledBack);
        assert_eq!(report.applied_roles, vec![DualWindowRole::FabricAuthoritative]);
        assert_eq!(report.rolled_back_roles, vec![DualWindowRole::FabricAuthoritative]);
        assert_eq!(report.failure_stage, Some(DualWindowSimulationStage::FabricVerify));
        assert_eq!(report.final_frames, plan.original_frames);
    }

    #[test]
    fn b5_neoforge_apply_fail_rolls_back_fabric() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::NeoForgeApplyFail,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RolledBack);
        assert_eq!(report.rolled_back_roles, vec![DualWindowRole::FabricAuthoritative]);
        assert_eq!(report.failure_stage, Some(DualWindowSimulationStage::NeoForgeApply));
        assert_eq!(report.final_frames, plan.original_frames);
    }

    #[test]
    fn b5_neoforge_verify_fail_rolls_back_both_in_reverse_order() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::NeoForgeVerifyFail,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RolledBack);
        assert_eq!(
            report.rolled_back_roles,
            vec![
                DualWindowRole::NeoForgeVisualDelegate,
                DualWindowRole::FabricAuthoritative
            ]
        );
        assert_eq!(report.failure_stage, Some(DualWindowSimulationStage::NeoForgeVerify));
        assert_eq!(report.final_frames, plan.original_frames);
    }

    #[test]
    fn b5_neoforge_partial_mutate_is_detected_and_rolled_back() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::NeoForgePartialMutate(bounds(333.0, 222.0, 700.0, 400.0)),
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RolledBack);
        assert_eq!(
            report.rolled_back_roles,
            vec![
                DualWindowRole::NeoForgeVisualDelegate,
                DualWindowRole::FabricAuthoritative
            ]
        );
        assert_eq!(report.final_frames, plan.original_frames);
    }

    #[test]
    fn b5_fabric_rollback_fail_reports_incomplete() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::FabricRollbackFail,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RollbackIncomplete);
        assert_eq!(report.rolled_back_roles, vec![DualWindowRole::NeoForgeVisualDelegate]);
        assert_eq!(report.rollback_failures.len(), 1);
        assert_eq!(report.rollback_failures[0].role, DualWindowRole::FabricAuthoritative);
        assert_eq!(report.final_frames.neoforge, plan.original_frames.neoforge);
        assert_eq!(report.final_frames.fabric, plan.target_frames.fabric);
    }

    #[test]
    fn b5_neoforge_rollback_fail_reports_incomplete() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::NeoForgeRollbackFail,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RollbackIncomplete);
        assert_eq!(report.rolled_back_roles, vec![DualWindowRole::FabricAuthoritative]);
        assert_eq!(report.rollback_failures.len(), 1);
        assert_eq!(
            report.rollback_failures[0].role,
            DualWindowRole::NeoForgeVisualDelegate
        );
    }

    #[test]
    fn b5_both_rollback_fail_reports_double_failure() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::BothRollbackFail,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RollbackIncomplete);
        assert!(report.rolled_back_roles.is_empty());
        assert_eq!(report.rollback_failures.len(), 2);
    }

    #[test]
    fn b5_identity_change_during_rollback_refuses_restore() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::IdentityChangedDuringRollback {
                role: DualWindowRole::NeoForgeVisualDelegate,
            },
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RollbackIncomplete);
        assert_eq!(report.rollback_failures.len(), 1);
        assert_eq!(
            report.rollback_failures[0].role,
            DualWindowRole::NeoForgeVisualDelegate
        );
        // Refused to mutate NeoForge after identity change, so it stayed at target_frames.neoforge.
        assert_eq!(report.final_frames.neoforge, plan.target_frames.neoforge);
    }

    #[test]
    fn b5_original_verify_fail_after_rollback_does_not_report_rolled_back() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::OriginalVerifyFailAfterRollback {
                role: DualWindowRole::FabricAuthoritative,
            },
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RollbackIncomplete);
        assert_eq!(
            report.rollback_failures[0].stage,
            DualWindowSimulationStage::FabricRollbackVerify
        );
    }

    #[test]
    fn b5_rejects_expired_or_forged_preflight() {
        let (mut preflight, plan, mut windows, procs) = build_valid_b5_plan();

        // Forged transaction_ready=true rejected at plan construction.
        preflight.transaction_ready = true;
        assert_eq!(
            build_dual_window_transaction_plan(&preflight),
            Err(DualWindowPlanError::ForgedTransactionReady)
        );

        // Expired preflight (window geometry drifted) rejected at simulation start.
        windows[0].bounds.x += 50.0;
        let err = simulate_dual_window_transaction(&plan, &windows, &procs, DualWindowFault::None)
            .unwrap_err();
        assert_eq!(
            err,
            DualWindowSimulationError::PreflightExpired {
                role: DualWindowRole::FabricAuthoritative,
                reason: "original geometry drifted",
            }
        );
    }

    #[test]
    fn b5_inconsistent_final_state_refuses_commit_and_rolls_back() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let report = simulate_dual_window_transaction(
            &plan,
            &windows,
            &procs,
            DualWindowFault::InconsistentFinalState,
        )
        .unwrap();
        assert_eq!(report.state, DualWindowTransactionState::RolledBack);
        assert_eq!(report.failure_stage, Some(DualWindowSimulationStage::DualVerify));
        assert!(!report.transaction_ready);
    }

    #[test]
    fn b5_architecture_safety_no_ax_mutation_and_global_gate_disabled() {
        let dummy = window(1);
        assert_eq!(
            crate::window_accessibility::set_application_window_bounds(
                dummy.pid,
                &dummy,
                &bounds(10.0, 20.0, 800.0, 600.0),
            ),
            Err(crate::window_accessibility::AccessibilityError::WindowMutationDisabled)
        );
        // Pure-logic module must never call macOS AX setter or Accessibility APIs directly.
        let adapter_src = include_str!("window_transaction_adapter.rs");
        let prod_code = adapter_src
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        assert!(!prod_code.contains("AXUIElement"));
        assert!(!prod_code.contains("set_window_bounds"));
        assert!(!prod_code.contains("set_application_window_bounds"));
        assert!(!prod_code.contains("SingleWindowAxPermit"));
    }

    #[test]
    fn b5_plan_rejects_unverified_preflight_flags() {
        let (mut preflight, _, _, _) = build_valid_b5_plan();
        preflight.identity_verified = false;
        assert_eq!(
            build_dual_window_transaction_plan(&preflight),
            Err(DualWindowPlanError::PreflightNotVerified("identity_verified=false"))
        );

        let (mut preflight2, _, _, _) = build_valid_b5_plan();
        preflight2.geometry_stable = false;
        assert_eq!(
            build_dual_window_transaction_plan(&preflight2),
            Err(DualWindowPlanError::PreflightNotVerified("geometry_stable=false"))
        );
    }

    // --- Stage B-6: Plan Integrity Tests ---

    fn b6_check_process(pid: u32) -> (Option<PeerIdentity>, Option<ProcessStartTime>) {
        dual_process_check(pid)
    }

    #[test]
    fn b6_integrity_rejects_tampered_fabric_identity() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.fabric_identity.pid += 1;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::PlanFieldTampered("fabric_identity"))
        );
    }

    #[test]
    fn b6_integrity_rejects_tampered_neoforge_identity() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.neoforge_identity.window_id += 1;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::PlanFieldTampered("neoforge_identity"))
        );
    }

    #[test]
    fn b6_integrity_rejects_tampered_original_bounds() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.original_frames.fabric.x += 5.0;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::PlanFieldTampered("original_frames"))
        );
    }

    #[test]
    fn b6_integrity_rejects_tampered_target_bounds() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.target_frames.neoforge.x += 5.0;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::PlanFieldTampered("target_frames"))
        );
    }

    #[test]
    fn b6_integrity_rejects_role_swapped() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.fabric_identity.role = DualWindowRole::NeoForgeVisualDelegate;
        plan.seal.fabric_identity.role = DualWindowRole::NeoForgeVisualDelegate;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::RoleSwapped)
        );
    }

    #[test]
    fn b6_integrity_rejects_duplicate_pid() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.neoforge_identity.pid = plan.fabric_identity.pid;
        plan.seal.neoforge_identity.pid = plan.fabric_identity.pid;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::DuplicatePid {
                pid: plan.fabric_identity.pid
            })
        );
    }

    #[test]
    fn b6_integrity_rejects_duplicate_window_id() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.neoforge_identity.window_id = plan.fabric_identity.window_id;
        plan.seal.neoforge_identity.window_id = plan.fabric_identity.window_id;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::DuplicateWindowId {
                window_id: plan.fabric_identity.window_id
            })
        );
    }

    #[test]
    fn b6_integrity_rejects_expired_preflight() {
        let (_, plan, mut windows, _) = build_valid_b5_plan();
        windows[0].bounds.x += 25.0;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::PreflightExpired {
                role: DualWindowRole::FabricAuthoritative,
                reason: "original bounds drifted",
            })
        );
    }

    #[test]
    fn b6_integrity_rejects_forged_preflight() {
        let (mut preflight, mut plan, windows, _) = build_valid_b5_plan();
        preflight.preflight_provenance.authentic = false;
        assert_eq!(
            build_dual_window_transaction_plan(&preflight),
            Err(DualWindowPlanError::PreflightNotVerified("forged preflight provenance"))
        );

        plan.seal.provenance_authentic = false;
        assert_eq!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::ForgedPreflightProvenance)
        );
    }

    #[test]
    fn b6_integrity_rejects_target_out_of_display_bounds() {
        let (_, mut plan, windows, _) = build_valid_b5_plan();
        plan.target_frames.fabric.x = 5000.0;
        plan.seal.target_frames.fabric.x = 5000.0;
        plan.apply_steps[0].to_bounds.x = 5000.0;
        assert!(matches!(
            validate_dual_window_plan_integrity(&plan, &dual_displays(), &windows, b6_check_process),
            Err(DualWindowPlanIntegrityError::TargetOutOfDisplayBounds {
                role: DualWindowRole::FabricAuthoritative,
                ..
            })
        ));
    }

    // --- Stage B-6: Identity Continuity Tests ---

    #[test]
    fn b6_continuity_rejects_fabric_audit_token_change() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        let err = validator
            .validate_checkpoint(
                DualWindowIdentityCheckpoint::PreFabricApply,
                &windows,
                &dual_displays(),
                |pid| {
                    if pid == 5962 {
                        (Some(test_identity(5962, 99)), Some(test_start_time(1_700_000_100)))
                    } else {
                        dual_process_check(pid)
                    }
                },
            )
            .unwrap_err();
        assert_eq!(
            err,
            DualWindowIdentityError::IdentityChanged {
                checkpoint: DualWindowIdentityCheckpoint::PreFabricApply,
                role: DualWindowRole::FabricAuthoritative,
                reason: "audit_token",
            }
        );
    }

    #[test]
    fn b6_continuity_rejects_neoforge_audit_token_change() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        let err = validator
            .validate_checkpoint(
                DualWindowIdentityCheckpoint::PreNeoForgeApply,
                &windows,
                &dual_displays(),
                |pid| {
                    if pid == 6169 {
                        (Some(test_identity(6169, 99)), Some(test_start_time(1_700_000_200)))
                    } else {
                        dual_process_check(pid)
                    }
                },
            )
            .unwrap_err();
        assert_eq!(
            err,
            DualWindowIdentityError::IdentityChanged {
                checkpoint: DualWindowIdentityCheckpoint::PreNeoForgeApply,
                role: DualWindowRole::NeoForgeVisualDelegate,
                reason: "audit_token",
            }
        );
    }

    #[test]
    fn b6_continuity_rejects_pid_version_change() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        let err = validator
            .validate_checkpoint(
                DualWindowIdentityCheckpoint::PostFabricVerify,
                &windows,
                &dual_displays(),
                |pid| {
                    if pid == 5962 {
                        let mut id = test_identity(5962, 11);
                        id.pid_version = 777;
                        (Some(id), Some(test_start_time(1_700_000_100)))
                    } else {
                        dual_process_check(pid)
                    }
                },
            )
            .unwrap_err();
        assert_eq!(
            err,
            DualWindowIdentityError::IdentityChanged {
                checkpoint: DualWindowIdentityCheckpoint::PostFabricVerify,
                role: DualWindowRole::FabricAuthoritative,
                reason: "pid_version",
            }
        );
    }

    #[test]
    fn b6_continuity_rejects_start_time_change() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        let err = validator
            .validate_checkpoint(
                DualWindowIdentityCheckpoint::PostNeoForgeVerify,
                &windows,
                &dual_displays(),
                |pid| {
                    if pid == 6169 {
                        (Some(test_identity(6169, 22)), Some(test_start_time(1_700_999_999)))
                    } else {
                        dual_process_check(pid)
                    }
                },
            )
            .unwrap_err();
        assert_eq!(
            err,
            DualWindowIdentityError::IdentityChanged {
                checkpoint: DualWindowIdentityCheckpoint::PostNeoForgeVerify,
                role: DualWindowRole::NeoForgeVisualDelegate,
                reason: "process start_time",
            }
        );
    }

    #[test]
    fn b6_continuity_rejects_owner_name_change() {
        let (_, plan, mut windows, _) = build_valid_b5_plan();
        windows[0].owner_name = Some("OtherApp".to_owned());
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        assert_eq!(
            validator.validate_checkpoint(
                DualWindowIdentityCheckpoint::FinalDualVerify,
                &windows,
                &dual_displays(),
                b6_check_process,
            ),
            Err(DualWindowIdentityError::IdentityChanged {
                checkpoint: DualWindowIdentityCheckpoint::FinalDualVerify,
                role: DualWindowRole::FabricAuthoritative,
                reason: "owner",
            })
        );
    }

    #[test]
    fn b6_continuity_rejects_title_change() {
        let (_, plan, mut windows, _) = build_valid_b5_plan();
        windows[1].title = Some("Changed Title".to_owned());
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        assert_eq!(
            validator.validate_checkpoint(
                DualWindowIdentityCheckpoint::FinalDualVerify,
                &windows,
                &dual_displays(),
                b6_check_process,
            ),
            Err(DualWindowIdentityError::IdentityChanged {
                checkpoint: DualWindowIdentityCheckpoint::FinalDualVerify,
                role: DualWindowRole::NeoForgeVisualDelegate,
                reason: "title",
            })
        );
    }

    #[test]
    fn b6_continuity_rejects_window_disappeared() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        assert_eq!(
            validator.validate_checkpoint(
                DualWindowIdentityCheckpoint::PostPreflight,
                &[windows[1].clone()],
                &dual_displays(),
                b6_check_process,
            ),
            Err(DualWindowIdentityError::WindowDisappeared {
                checkpoint: DualWindowIdentityCheckpoint::PostPreflight,
                role: DualWindowRole::FabricAuthoritative,
                window_id: 25401,
            })
        );
    }

    #[test]
    fn b6_continuity_rejects_process_exited() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        assert_eq!(
            validator.validate_checkpoint(
                DualWindowIdentityCheckpoint::PostRollback,
                &windows,
                &dual_displays(),
                |pid| {
                    if pid == 6169 {
                        (None, None)
                    } else {
                        dual_process_check(pid)
                    }
                },
            ),
            Err(DualWindowIdentityError::ProcessExited {
                checkpoint: DualWindowIdentityCheckpoint::PostRollback,
                role: DualWindowRole::NeoForgeVisualDelegate,
                pid: 6169,
            })
        );
    }

    #[test]
    fn b6_continuity_rejects_display_topology_change() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        let mut displays = dual_displays();
        displays[0].bounds.width = 1920.0;
        assert_eq!(
            validator.validate_checkpoint(
                DualWindowIdentityCheckpoint::PrePermit,
                &windows,
                &displays,
                b6_check_process,
            ),
            Err(DualWindowIdentityError::DisplayTopologyChanged {
                checkpoint: DualWindowIdentityCheckpoint::PrePermit,
            })
        );
    }

    #[test]
    fn b6_continuity_rejects_identity_change_at_pre_rollback() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let validator = DualWindowIdentityValidator::from_plan(&plan);
        let cp = DualWindowIdentityCheckpoint::PreRollback {
            role: DualWindowRole::NeoForgeVisualDelegate,
        };
        assert_eq!(
            validator.validate_checkpoint(
                cp,
                &windows,
                &dual_displays(),
                |pid| {
                    if pid == 6169 {
                        (Some(test_identity(6169, 88)), Some(test_start_time(1_700_000_200)))
                    } else {
                        dual_process_check(pid)
                    }
                },
            ),
            Err(DualWindowIdentityError::IdentityChanged {
                checkpoint: cp,
                role: DualWindowRole::NeoForgeVisualDelegate,
                reason: "audit_token",
            })
        );
    }

    #[test]
    fn b6_simulator_executes_via_executor_trait_without_ax_setter() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        let mut sim = DualWindowMemorySimulator {
            current_windows: windows,
            current_processes: procs,
            fault: DualWindowFault::None,
        };
        let report = sim.execute(&plan).unwrap();
        assert_eq!(report.state, DualWindowTransactionState::Committed);
        assert!(!report.transaction_ready);
    }

    // --- Stage B-7: Adversarial Fault State Machine & Provenance Audit Tests ---

    #[test]
    fn b7_fault_state_machine_never_reports_rolled_back_on_partial_or_uncertain_recovery() {
        let (_, plan, windows, procs) = build_valid_b5_plan();
        for fault in [
            DualWindowFault::FabricRollbackFail,
            DualWindowFault::NeoForgeRollbackFail,
            DualWindowFault::BothRollbackFail,
            DualWindowFault::IdentityChangedDuringRollback {
                role: DualWindowRole::FabricAuthoritative,
            },
            DualWindowFault::OriginalVerifyFailAfterRollback {
                role: DualWindowRole::NeoForgeVisualDelegate,
            },
        ] {
            let report =
                simulate_dual_window_transaction(&plan, &windows, &procs, fault.clone()).unwrap();
            assert_eq!(
                report.state,
                DualWindowTransactionState::RollbackIncomplete,
                "fault {fault:?} must report RollbackIncomplete, never RolledBack"
            );
            assert!(!report.rollback_failures.is_empty());
            assert!(!report.transaction_ready);
        }
    }

    #[test]
    fn b7_provenance_and_seal_only_issued_from_preflight_and_plan_builder() {
        let adapter_src = include_str!("window_transaction_adapter.rs");
        let prod = adapter_src
            .split("#[cfg(test)]\nmod execution_tests")
            .next()
            .expect("production section");
        assert_eq!(
            prod.matches("preflight_provenance: PreflightProvenance {").count(),
            1,
            "PreflightProvenance must have a single issuer"
        );
        assert_eq!(
            prod.matches("Ok(DualWindowTransactionPlan {").count(),
            1,
            "DualWindowTransactionPlan must have a single constructor"
        );
        assert_eq!(
            prod.matches("let seal = DualWindowPlanSeal {").count(),
            1,
            "DualWindowPlanSeal must have a single issuer"
        );
    }

    // --- Stage B-8: System-Level Safety & Fault Recovery Tests ---

    fn b8_live_jvms(plan: &DualWindowTransactionPlan) -> (JvmLifecycleSnapshot, JvmLifecycleSnapshot) {
        (
            JvmLifecycleSnapshot {
                role: DualWindowRole::FabricAuthoritative,
                pid: plan.fabric_identity.pid,
                peer_identity: Some(plan.fabric_identity.peer_identity.clone()),
                start_time: Some(plan.fabric_identity.start_time.clone()),
                liveness: JvmProcessLiveness::Running,
            },
            JvmLifecycleSnapshot {
                role: DualWindowRole::NeoForgeVisualDelegate,
                pid: plan.neoforge_identity.pid,
                peer_identity: Some(plan.neoforge_identity.peer_identity.clone()),
                start_time: Some(plan.neoforge_identity.start_time.clone()),
                liveness: JvmProcessLiveness::Running,
            },
        )
    }

    #[test]
    fn b8_fabric_jvm_crash_aborts_without_advancing_or_restoring() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (mut f_jvm, n_jvm) = b8_live_jvms(&plan);
        f_jvm.liveness = JvmProcessLiveness::Crashed { signal: Some(11) };

        let out = evaluate_dual_jvm_lifecycle(
            &plan.fabric_identity,
            &plan.neoforge_identity,
            &f_jvm,
            &n_jvm,
        );
        assert!(matches!(
            out,
            JvmLifecycleOutcome::Aborted {
                role: DualWindowRole::FabricAuthoritative,
                liveness: JvmProcessLiveness::Crashed { signal: Some(11) },
                allow_recovery_to_role: false,
                allow_advance_other_window: false,
                ..
            }
        ));
    }

    #[test]
    fn b8_neoforge_jvm_crash_aborts_without_advancing_or_restoring() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, mut n_jvm) = b8_live_jvms(&plan);
        n_jvm.liveness = JvmProcessLiveness::Crashed { signal: Some(6) };

        let out = evaluate_dual_jvm_lifecycle(
            &plan.fabric_identity,
            &plan.neoforge_identity,
            &f_jvm,
            &n_jvm,
        );
        assert!(matches!(
            out,
            JvmLifecycleOutcome::Aborted {
                role: DualWindowRole::NeoForgeVisualDelegate,
                liveness: JvmProcessLiveness::Crashed { signal: Some(6) },
                allow_recovery_to_role: false,
                allow_advance_other_window: false,
                ..
            }
        ));
    }

    #[test]
    fn b8_fabric_jvm_exited_aborts_and_blocks_recovery() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (mut f_jvm, n_jvm) = b8_live_jvms(&plan);
        f_jvm.liveness = JvmProcessLiveness::Exited { exit_code: Some(1) };

        let out = evaluate_dual_jvm_lifecycle(
            &plan.fabric_identity,
            &plan.neoforge_identity,
            &f_jvm,
            &n_jvm,
        );
        assert!(matches!(
            out,
            JvmLifecycleOutcome::Aborted {
                role: DualWindowRole::FabricAuthoritative,
                liveness: JvmProcessLiveness::Exited { exit_code: Some(1) },
                allow_recovery_to_role: false,
                allow_advance_other_window: false,
                ..
            }
        ));
    }

    #[test]
    fn b8_jvm_pid_reuse_detected_as_identity_unconfirmed() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (mut f_jvm, n_jvm) = b8_live_jvms(&plan);
        f_jvm.peer_identity.as_mut().unwrap().pid_version += 1;

        let out = evaluate_dual_jvm_lifecycle(
            &plan.fabric_identity,
            &plan.neoforge_identity,
            &f_jvm,
            &n_jvm,
        );
        assert!(matches!(
            out,
            JvmLifecycleOutcome::Aborted {
                role: DualWindowRole::FabricAuthoritative,
                liveness: JvmProcessLiveness::IdentityUnconfirmed,
                allow_recovery_to_role: false,
                allow_advance_other_window: false,
                ..
            }
        ));
    }

    #[test]
    fn b8_jvm_unresponsive_is_distinct_from_exited() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, mut n_jvm) = b8_live_jvms(&plan);
        n_jvm.liveness = JvmProcessLiveness::Unresponsive;

        let out = evaluate_dual_jvm_lifecycle(
            &plan.fabric_identity,
            &plan.neoforge_identity,
            &f_jvm,
            &n_jvm,
        );
        match out {
            JvmLifecycleOutcome::Aborted {
                liveness,
                allow_advance_other_window,
                allow_recovery_to_role,
                ..
            } => {
                assert_eq!(liveness, JvmProcessLiveness::Unresponsive);
                assert_ne!(liveness, JvmProcessLiveness::Exited { exit_code: None });
                assert!(!allow_advance_other_window);
                assert!(!allow_recovery_to_role);
            }
            JvmLifecycleOutcome::Healthy => panic!("unresponsive JVM must abort"),
        }
    }

    #[test]
    fn b8_window_server_lag_settles_to_geometry_stable() {
        let snap = test_snapshot_with_full_identity();
        let w_orig = window(1);
        let mut w_target = window(1);
        w_target.bounds = snap.target_bounds.clone();
        let seq = [w_orig, w_target.clone(), w_target];
        let idx = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let res = assess_window_server_geometry(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || {
                let mut i = idx.borrow_mut();
                let item = seq[*i].clone();
                *i += 1;
                Ok::<_, &'static str>(vec![item])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            res,
            WindowServerGeometryAssessment::GeometryStable { samples: 3, .. }
        ));
    }

    #[test]
    fn b8_window_disappeared_yields_geometry_indeterminate() {
        let snap = test_snapshot_with_full_identity();
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let res = assess_window_server_geometry(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(Vec::<DiscoveredWindow>::new()),
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            res,
            WindowServerGeometryAssessment::GeometryIndeterminate { .. }
        ));
    }

    #[test]
    fn b8_window_geometry_drifted_assessed_as_geometry_drifted() {
        let snap = test_snapshot_with_full_identity();
        let mut w_drifted = window(1);
        w_drifted.bounds = bounds(410.0, 410.0, 700.0, 900.0);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let res = assess_window_server_geometry(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![w_drifted.clone()]),
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            res,
            WindowServerGeometryAssessment::GeometryDrifted { .. }
        ));
    }

    #[test]
    fn b8_window_geometry_oscillating_yields_geometry_indeterminate() {
        let snap = test_snapshot_with_full_identity();
        let mut w_a = window(1);
        w_a.bounds = bounds(10.0, 464.0, 700.0, 900.0);
        let mut w_b = window(1);
        w_b.bounds = bounds(320.0, 464.0, 700.0, 900.0);
        let toggle = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let res = assess_window_server_geometry(
            &snap,
            &snap.target_bounds,
            WindowSettleConfig::default(),
            || {
                let mut t = toggle.borrow_mut();
                *t += 1;
                Ok::<_, &'static str>(vec![if *t % 2 == 0 {
                    w_a.clone()
                } else {
                    w_b.clone()
                }])
            },
            |pid| (Some(test_identity(pid, 7)), Some(test_start_time(1_700_000_000))),
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            res,
            WindowServerGeometryAssessment::GeometryIndeterminate { .. }
        ));
    }

    #[test]
    fn b8_display_main_switch_invalidates_topology() {
        let base = dual_displays();
        let fp1 = capture_display_topology_fingerprint(&base);
        let mut switched = base;
        switched[0].is_main = false;
        let fp2 = capture_display_topology_fingerprint(&switched);
        assert!(matches!(
            compare_display_topology(&fp1, &fp2),
            DisplayTopologyChange::Invalidated { .. }
        ));
    }

    #[test]
    fn b8_display_unplugged_invalidates_topology() {
        let fp1 = capture_display_topology_fingerprint(&dual_displays());
        let fp2 = capture_display_topology_fingerprint(&[]);
        assert!(matches!(
            compare_display_topology(&fp1, &fp2),
            DisplayTopologyChange::Invalidated { .. }
        ));
    }

    #[test]
    fn b8_display_hotplug_added_invalidates_topology() {
        let mut displays = dual_displays();
        let fp1 = capture_display_topology_fingerprint(&displays);
        let mut second = displays[0].clone();
        second.display_id = 2;
        second.is_main = false;
        second.bounds.x = 1470.0;
        displays.push(second);
        let fp2 = capture_display_topology_fingerprint(&displays);
        assert!(matches!(
            compare_display_topology(&fp1, &fp2),
            DisplayTopologyChange::Invalidated { .. }
        ));
    }

    #[test]
    fn b8_display_resolution_change_invalidates_topology() {
        let mut displays = dual_displays();
        let fp1 = capture_display_topology_fingerprint(&displays);
        displays[0].pixel_width = 3840;
        let fp2 = capture_display_topology_fingerprint(&displays);
        assert!(matches!(
            compare_display_topology(&fp1, &fp2),
            DisplayTopologyChange::Invalidated { .. }
        ));
    }

    #[test]
    fn b8_display_scale_change_invalidates_topology() {
        let mut displays = dual_displays();
        let fp1 = capture_display_topology_fingerprint(&displays);
        displays[0].scale_x = 1.0;
        let fp2 = capture_display_topology_fingerprint(&displays);
        assert!(matches!(
            compare_display_topology(&fp1, &fp2),
            DisplayTopologyChange::Invalidated { .. }
        ));
    }

    #[test]
    fn b8_display_origin_change_invalidates_topology() {
        let mut displays = dual_displays();
        let fp1 = capture_display_topology_fingerprint(&displays);
        displays[0].bounds.x = -1470.0;
        let fp2 = capture_display_topology_fingerprint(&displays);
        assert!(matches!(
            compare_display_topology(&fp1, &fp2),
            DisplayTopologyChange::Invalidated { .. }
        ));
    }

    #[test]
    fn b8_ax_timeout_indeterminate_never_retries_blindly() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, _) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let outcome = IndeterminateAxOutcome::AxTimeout {
            role: DualWindowRole::FabricAuthoritative,
            intended_target: plan.target_frames.fabric.clone(),
            elapsed_ms: 500,
        };
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        // Window disappeared after AX timeout -> must abort, prohibit retry & blind restore.
        let decision = resolve_indeterminate_ax_outcome(
            &outcome,
            &plan.fabric_identity,
            &plan.original_frames.fabric,
            &fp,
            &dual_displays(),
            &f_jvm,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(Vec::<DiscoveredWindow>::new()),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            decision,
            IndeterminateRecoveryDecision::AbortRequireRepreflight {
                role: DualWindowRole::FabricAuthoritative,
                allow_ax_retry: false,
                allow_blind_restore: false,
                ..
            }
        ));
    }

    #[test]
    fn b8_ax_outcome_unknown_with_oscillation_aborts_and_requires_repreflight() {
        let (_, plan, mut windows, _) = build_valid_b5_plan();
        let (f_jvm, _) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let outcome = IndeterminateAxOutcome::OutcomeUnknown {
            role: DualWindowRole::FabricAuthoritative,
            intended_target: plan.target_frames.fabric.clone(),
            reason: "IPC channel dropped mid-AX",
        };
        let toggle = RefCell::new(0usize);
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let decision = resolve_indeterminate_ax_outcome(
            &outcome,
            &plan.fabric_identity,
            &plan.original_frames.fabric,
            &fp,
            &dual_displays(),
            &f_jvm,
            WindowSettleConfig::default(),
            || {
                let mut t = toggle.borrow_mut();
                *t += 1;
                let mut w = windows[0].clone();
                w.bounds.x = if *t % 2 == 0 { 10.0 } else { 300.0 };
                Ok::<_, &'static str>(vec![w])
            },
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            decision,
            IndeterminateRecoveryDecision::AbortRequireRepreflight {
                allow_ax_retry: false,
                allow_blind_restore: false,
                ..
            }
        ));
    }

    #[test]
    fn b8_ax_outcome_unknown_confirmed_at_original_skips_restore() {
        let (_, plan, windows, _) = build_valid_b5_plan();
        let (f_jvm, _) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let outcome = IndeterminateAxOutcome::OutcomeUnknown {
            role: DualWindowRole::FabricAuthoritative,
            intended_target: plan.target_frames.fabric.clone(),
            reason: "timeout before commit",
        };
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let decision = resolve_indeterminate_ax_outcome(
            &outcome,
            &plan.fabric_identity,
            &plan.original_frames.fabric,
            &fp,
            &dual_displays(),
            &f_jvm,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![windows[0].clone()]),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            decision,
            IndeterminateRecoveryDecision::ConfirmedAtOriginalNoRestore {
                role: DualWindowRole::FabricAuthoritative,
                ..
            }
        ));
    }

    #[test]
    fn b8_ax_outcome_unknown_settled_at_target_becomes_safe_rollback_candidate() {
        let (_, plan, mut windows, _) = build_valid_b5_plan();
        windows[0].bounds = plan.target_frames.fabric.clone();
        let (f_jvm, _) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let outcome = IndeterminateAxOutcome::AxTimeout {
            role: DualWindowRole::FabricAuthoritative,
            intended_target: plan.target_frames.fabric.clone(),
            elapsed_ms: 500,
        };
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);

        let decision = resolve_indeterminate_ax_outcome(
            &outcome,
            &plan.fabric_identity,
            &plan.original_frames.fabric,
            &fp,
            &dual_displays(),
            &f_jvm,
            WindowSettleConfig::default(),
            || Ok::<_, &'static str>(vec![windows[0].clone()]),
            dual_process_check,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        );
        assert!(matches!(
            decision,
            IndeterminateRecoveryDecision::SafeRollbackCandidate {
                role: DualWindowRole::FabricAuthoritative,
                ..
            }
        ));
    }

    #[test]
    fn b8_fabric_succeeded_neoforge_unknown_fails_closed() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, n_jvm) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let outcome = IndeterminateAxOutcome::OutcomeUnknown {
            role: DualWindowRole::NeoForgeVisualDelegate,
            intended_target: plan.target_frames.neoforge.clone(),
            reason: "NeoForge AX outcome unknown after Fabric succeeded",
        };
        let report = evaluate_system_recovery(
            &plan,
            &plan.original_frames,
            Some(&plan.target_frames),
            &f_jvm,
            &n_jvm,
            &fp,
            &dual_displays(),
            &OverlayStatus::Active,
            &KernelStatus::Healthy,
            Some(&outcome),
            || Ok(()),
        );
        assert_eq!(
            report.final_tx_state,
            DualWindowTransactionState::RollbackIncomplete
        );
        assert!(!report.minecraft_windows_restored);
        assert!(report.requires_repreflight);
        assert!(!report.transaction_ready);
    }

    #[test]
    fn b8_rust_kernel_abnormal_exit_fails_closed() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, n_jvm) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let report = evaluate_system_recovery(
            &plan,
            &plan.original_frames,
            Some(&plan.original_frames),
            &f_jvm,
            &n_jvm,
            &fp,
            &dual_displays(),
            &OverlayStatus::Active,
            &KernelStatus::AbnormalExit {
                reason: "kernel panic",
            },
            None,
            || Ok(()),
        );
        assert_eq!(report.consistency, SystemConsistencyState::RustKernelExited);
        assert_eq!(report.final_tx_state, DualWindowTransactionState::Aborted);
        assert!(!report.minecraft_windows_restored);
        assert!(!report.transaction_ready);
    }

    #[test]
    fn b8_swift_overlay_exited_cleans_up_without_claiming_windows_restored() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, n_jvm) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let report = evaluate_system_recovery(
            &plan,
            &plan.original_frames,
            Some(&plan.original_frames),
            &f_jvm,
            &n_jvm,
            &fp,
            &dual_displays(),
            &OverlayStatus::ExitedUnexpectedly,
            &KernelStatus::Healthy,
            None,
            || Ok(()),
        );
        assert_eq!(
            report.consistency,
            SystemConsistencyState::OverlayExited {
                overlay_cleaned_up: true,
            }
        );
        assert!(report.overlay_cleanup_attempted);
        assert!(report.overlay_cleaned_up);
        assert!(!report.minecraft_windows_restored);
        assert_eq!(report.final_tx_state, DualWindowTransactionState::Aborted);
        assert!(report.requires_repreflight);
        assert!(!report.transaction_ready);
    }

    #[test]
    fn b8_overlay_cleanup_failure_reported_without_claiming_windows_restored() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, n_jvm) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let report = evaluate_system_recovery(
            &plan,
            &plan.original_frames,
            Some(&plan.original_frames),
            &f_jvm,
            &n_jvm,
            &fp,
            &dual_displays(),
            &OverlayStatus::CleanupFailed {
                reason: "UDS socket stuck",
            },
            &KernelStatus::Healthy,
            None,
            || Err("cleanup_failed"),
        );
        assert_eq!(
            report.consistency,
            SystemConsistencyState::OverlayExited {
                overlay_cleaned_up: false,
            }
        );
        assert!(report.overlay_cleanup_attempted);
        assert!(!report.overlay_cleaned_up);
        assert!(!report.minecraft_windows_restored);
        assert!(!report.transaction_ready);
    }

    #[test]
    fn b8_os_fabric_geometry_diverged_from_rust_state_fails_closed() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, n_jvm) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let mut os_frames = plan.original_frames.clone();
        os_frames.fabric.x += 40.0;

        let report = evaluate_system_recovery(
            &plan,
            &plan.original_frames,
            Some(&os_frames),
            &f_jvm,
            &n_jvm,
            &fp,
            &dual_displays(),
            &OverlayStatus::Active,
            &KernelStatus::Healthy,
            None,
            || Ok(()),
        );
        assert!(matches!(
            report.consistency,
            SystemConsistencyState::DivergedFromRustState {
                role: DualWindowRole::FabricAuthoritative,
                ..
            }
        ));
        assert_eq!(
            report.final_tx_state,
            DualWindowTransactionState::RollbackIncomplete
        );
        assert!(!report.minecraft_windows_restored);
        assert!(!report.transaction_ready);
    }

    #[test]
    fn b8_os_neoforge_geometry_diverged_from_rust_state_fails_closed() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, n_jvm) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let mut os_frames = plan.original_frames.clone();
        os_frames.neoforge.y += 40.0;

        let report = evaluate_system_recovery(
            &plan,
            &plan.original_frames,
            Some(&os_frames),
            &f_jvm,
            &n_jvm,
            &fp,
            &dual_displays(),
            &OverlayStatus::Active,
            &KernelStatus::Healthy,
            None,
            || Ok(()),
        );
        assert!(matches!(
            report.consistency,
            SystemConsistencyState::DivergedFromRustState {
                role: DualWindowRole::NeoForgeVisualDelegate,
                ..
            }
        ));
        assert_eq!(
            report.final_tx_state,
            DualWindowTransactionState::RollbackIncomplete
        );
        assert!(!report.minecraft_windows_restored);
        assert!(!report.transaction_ready);
    }

    #[test]
    fn b8_consistent_original_state_reports_rolled_back_and_transaction_ready_false() {
        let (_, plan, _, _) = build_valid_b5_plan();
        let (f_jvm, n_jvm) = b8_live_jvms(&plan);
        let fp = capture_display_topology_fingerprint(&dual_displays());
        let report = evaluate_system_recovery(
            &plan,
            &plan.original_frames,
            Some(&plan.original_frames),
            &f_jvm,
            &n_jvm,
            &fp,
            &dual_displays(),
            &OverlayStatus::Active,
            &KernelStatus::Healthy,
            None,
            || Ok(()),
        );
        assert_eq!(
            report.consistency,
            SystemConsistencyState::ConsistentWithRustState
        );
        assert_eq!(
            report.final_tx_state,
            DualWindowTransactionState::RolledBack
        );
        assert!(report.minecraft_windows_restored);
        assert!(!report.requires_repreflight);
        assert!(!report.transaction_ready);
    }
}

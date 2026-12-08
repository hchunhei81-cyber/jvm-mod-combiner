use crate::window_discovery::{DiscoveredWindow, WindowBounds};
use std::error::Error;
use std::ffi::{CStr, c_char, c_void};
use std::fmt;
use std::ptr;
use std::ptr::NonNull;

#[derive(Debug, Clone, PartialEq)]
pub struct AccessibilityWindow {
    pub index: usize,
    pub title: Option<String>,
    pub bounds: Option<WindowBounds>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackError {
    pub stage: &'static str,
    pub detail: String,
}

// Used by the staged rollback execution path.
#[allow(dead_code)]
impl RollbackError {
    fn new(stage: &'static str, detail: impl Into<String>) -> Self {
        Self {
            stage,
            detail: detail.into(),
        }
    }

    fn from_accessibility(stage: &'static str, error: AccessibilityError) -> Self {
        Self::new(stage, error.to_string())
    }
}

impl fmt::Display for RollbackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.stage, self.detail)
    }
}

// Includes errors reserved for the staged transaction and rollback paths.
// Keep these variants as part of the planned safety contract.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessibilityError {
    /// All window mutations are disabled until identity authorization is complete.
    WindowMutationDisabled,
    UnsupportedPlatform,
    PermissionDenied,
    InvalidPid,
    ApplicationUnavailable,
    DeadlineExceeded,
    AxCall {
        operation: &'static str,
        code: i32,
    },
    InvalidReturnedType(&'static str),
    WindowIdentityUnavailable,
    WindowIdentityChanged(&'static str),
    WindowDiscoveryFailed,
    WindowNotFound,
    AmbiguousWindowMatch(usize),
    InvalidWindowBounds,
    ProcessMismatch {
        expected: u32,
        actual: u32,
    },
    AttributeNotSettable(&'static str),
    ValueCreationFailed(&'static str),
    VerificationFailed,
    VerificationMismatch {
        actual: String,
        expected: String,
    },
    RollbackFailed {
        operation: Box<AccessibilityError>,
        rollback: RollbackError,
    },
}

impl fmt::Display for AccessibilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowMutationDisabled => write!(
                f,
                "Window mutations are disabled: identity authorization and transaction safety are not yet approved"
            ),
            Self::UnsupportedPlatform => {
                write!(f, "Accessibility API is only available on macOS")
            }
            Self::PermissionDenied => {
                write!(f, "Accessibility permission is not granted")
            }
            Self::InvalidPid => write!(f, "PID must be a positive valid process ID"),
            Self::ApplicationUnavailable => {
                write!(f, "Could not create an Accessibility application element")
            }
            Self::DeadlineExceeded => {
                write!(f, "Accessibility inspection deadline exceeded")
            }
            Self::AxCall { operation, code } => {
                write!(f, "{operation} failed with AXError {code}")
            }
            Self::InvalidReturnedType(attribute) => {
                write!(f, "Unexpected CoreFoundation type for {attribute}")
            }
            Self::WindowIdentityUnavailable => {
                write!(
                    f,
                    "Window title or bounds are unavailable for safe matching"
                )
            }
            Self::WindowIdentityChanged(field) => {
                write!(f, "Window identity changed before modification: {field}")
            }
            Self::WindowDiscoveryFailed => {
                write!(f, "Could not re-discover windows before modification")
            }
            Self::WindowNotFound => {
                write!(f, "No Accessibility window matches the discovered window")
            }
            Self::AmbiguousWindowMatch(count) => {
                write!(
                    f,
                    "Window identity is ambiguous: {count} Accessibility windows match"
                )
            }
            Self::InvalidWindowBounds => {
                write!(f, "Window bounds contain invalid or non-positive geometry")
            }
            Self::ProcessMismatch { expected, actual } => {
                write!(f, "Window PID mismatch: expected {expected}, got {actual}")
            }
            Self::AttributeNotSettable(attribute) => {
                write!(f, "Accessibility attribute {attribute} is not settable")
            }
            Self::ValueCreationFailed(operation) => {
                write!(f, "Could not create Accessibility value for {operation}")
            }
            Self::VerificationFailed => {
                write!(
                    f,
                    "Window geometry did not match the requested bounds after update"
                )
            }
            Self::VerificationMismatch { actual, expected } => {
                write!(
                    f,
                    "Window geometry verification failed: {actual}; expected {expected}"
                )
            }
            Self::RollbackFailed {
                operation,
                rollback,
            } => {
                write!(
                    f,
                    "Window operation failed: {operation}; rollback also failed: {rollback}"
                )
            }
        }
    }
}

impl Error for AccessibilityError {}

fn check_ax_deadline(deadline: Option<std::time::Instant>) -> Result<(), AccessibilityError> {
    if deadline.is_some_and(|limit| std::time::Instant::now() >= limit) {
        return Err(AccessibilityError::DeadlineExceeded);
    }

    Ok(())
}

fn run_ax_stage_with_check<T>(
    check: &mut impl FnMut() -> Result<(), AccessibilityError>,
    operation: impl FnOnce() -> T,
) -> Result<T, AccessibilityError> {
    check()?;
    let result = operation();
    check()?;
    Ok(result)
}

fn run_ax_stage<T>(
    deadline: Option<std::time::Instant>,
    operation: impl FnOnce() -> T,
) -> Result<T, AccessibilityError> {
    let mut check = || check_ax_deadline(deadline);
    run_ax_stage_with_check(&mut check, operation)
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[test]
    fn expired_ax_deadline_is_rejected() {
        let deadline = std::time::Instant::now() - std::time::Duration::from_secs(1);

        assert_eq!(
            check_ax_deadline(Some(deadline)),
            Err(AccessibilityError::DeadlineExceeded)
        );
        assert_eq!(
            AccessibilityError::DeadlineExceeded.to_string(),
            "Accessibility inspection deadline exceeded"
        );
    }

    #[test]
    fn unexpired_ax_deadline_passes() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);

        assert_eq!(check_ax_deadline(Some(deadline)), Ok(()));
    }

    #[test]
    fn deadline_after_title_read_stops_position_read() {
        let mut check_count = 0;
        let mut check_deadline = || {
            check_count += 1;
            if check_count == 2 {
                Err(AccessibilityError::DeadlineExceeded)
            } else {
                Ok(())
            }
        };
        let mut title_reads = 0;
        let mut position_reads = 0;

        let result = (|| {
            let title_result = run_ax_stage_with_check(&mut check_deadline, || {
                title_reads += 1;
                Ok::<_, AccessibilityError>("target")
            })?;
            let _title = title_result?;

            let position_result = run_ax_stage_with_check(&mut check_deadline, || {
                position_reads += 1;
                Ok::<_, AccessibilityError>(())
            })?;
            position_result?;

            Ok::<(), AccessibilityError>(())
        })();

        assert_eq!(result, Err(AccessibilityError::DeadlineExceeded));
        assert_eq!(title_reads, 1);
        assert_eq!(position_reads, 0);
    }
}

/// Maximum difference, in logical screen points, accepted when matching
/// CoreGraphics geometry against Accessibility geometry.
const WINDOW_MATCH_TOLERANCE: f64 = 2.0;

fn valid_window_bounds(bounds: &WindowBounds) -> bool {
    [bounds.x, bounds.y, bounds.width, bounds.height]
        .iter()
        .all(|value| value.is_finite())
        && bounds.width > 0.0
        && bounds.height > 0.0
}

fn bounds_match(expected: &WindowBounds, actual: &WindowBounds) -> bool {
    valid_window_bounds(expected)
        && valid_window_bounds(actual)
        && (expected.x - actual.x).abs() <= WINDOW_MATCH_TOLERANCE
        && (expected.y - actual.y).abs() <= WINDOW_MATCH_TOLERANCE
        && (expected.width - actual.width).abs() <= WINDOW_MATCH_TOLERANCE
        && (expected.height - actual.height).abs() <= WINDOW_MATCH_TOLERANCE
}

/// Revalidate stable window identity without requiring unchanged geometry.
///
/// Rollback must use this check because a failed position/size write can
/// leave the window at an intermediate geometry.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
fn verify_fresh_window_identity_only(
    expected: &DiscoveredWindow,
    current_windows: &[DiscoveredWindow],
) -> Result<(), AccessibilityError> {
    let matches: Vec<&DiscoveredWindow> = current_windows
        .iter()
        .filter(|window| window.window_id == expected.window_id)
        .collect();

    if matches.is_empty() {
        return Err(AccessibilityError::WindowNotFound);
    }

    if matches.len() != 1 {
        return Err(AccessibilityError::AmbiguousWindowMatch(matches.len()));
    }

    let actual = matches[0];

    if actual.pid != expected.pid {
        return Err(AccessibilityError::ProcessMismatch {
            expected: expected.pid,
            actual: actual.pid,
        });
    }

    // Fail closed: owner and title must both be present and non-empty.
    // Two missing values are not proof of matching window identity.
    if expected.owner_name.as_deref().is_none_or(str::is_empty)
        || actual.owner_name.as_deref().is_none_or(str::is_empty)
    {
        return Err(AccessibilityError::WindowIdentityUnavailable);
    }

    if expected.title.as_deref().is_none_or(str::is_empty)
        || actual.title.as_deref().is_none_or(str::is_empty)
    {
        return Err(AccessibilityError::WindowIdentityUnavailable);
    }

    if actual.owner_name != expected.owner_name {
        return Err(AccessibilityError::WindowIdentityChanged("owner"));
    }

    if actual.title != expected.title {
        return Err(AccessibilityError::WindowIdentityChanged("title"));
    }

    Ok(())
}

/// Revalidate a previously discovered window against a fresh
/// CoreGraphics snapshot. Window IDs must be unique in the fresh snapshot.
/// This variant also requires geometry to remain unchanged.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
fn verify_fresh_window_identity(
    expected: &DiscoveredWindow,
    current_windows: &[DiscoveredWindow],
) -> Result<(), AccessibilityError> {
    verify_fresh_window_identity_only(expected, current_windows)?;

    let actual = current_windows
        .iter()
        .find(|window| window.window_id == expected.window_id)
        .ok_or(AccessibilityError::WindowNotFound)?;

    if !bounds_match(&expected.bounds, &actual.bounds) {
        return Err(AccessibilityError::WindowIdentityChanged("geometry"));
    }

    Ok(())
}

/// Verify that a failed window operation was rolled back to its original
/// geometry. Accessibility read-back can differ slightly, so use a
/// one-logical-point tolerance.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
fn geometry_matches(actual: &WindowBounds, expected: &WindowBounds) -> bool {
    const VERIFY_TOLERANCE: f64 = 1.0;

    valid_window_bounds(actual)
        && valid_window_bounds(expected)
        && (actual.x - expected.x).abs() <= VERIFY_TOLERANCE
        && (actual.y - expected.y).abs() <= VERIFY_TOLERANCE
        && (actual.width - expected.width).abs() <= VERIFY_TOLERANCE
        && (actual.height - expected.height).abs() <= VERIFY_TOLERANCE
}

/// Execute the window geometry mutation as one recoverable transaction.
///
/// Every operation failure triggers rollback, including a failed first
/// setter, because a failed system call does not prove that no mutation
/// occurred.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
fn run_window_transaction(
    mut set_position: impl FnMut() -> Result<(), AccessibilityError>,
    mut set_size: impl FnMut() -> Result<(), AccessibilityError>,
    mut verify: impl FnMut() -> Result<(), AccessibilityError>,
    mut rollback: impl FnMut() -> Result<(), RollbackError>,
) -> Result<(), AccessibilityError> {
    let operation = (|| {
        set_position()?;
        set_size()?;
        verify()
    })();

    match operation {
        Ok(()) => Ok(()),
        Err(error) => match rollback() {
            Ok(()) => Err(error),
            Err(rollback) => Err(AccessibilityError::RollbackFailed {
                operation: Box::new(error),
                rollback,
            }),
        },
    }
}

/// Execute a forward window transaction with an independent identity check
/// immediately before each Accessibility write.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
fn run_guarded_window_transaction(
    mut verify_target: impl FnMut(&'static str) -> Result<(), AccessibilityError>,
    mut set_position: impl FnMut() -> Result<(), AccessibilityError>,
    mut set_size: impl FnMut() -> Result<(), AccessibilityError>,
    mut verify_geometry: impl FnMut() -> Result<(), AccessibilityError>,
    mut rollback: impl FnMut() -> Result<(), RollbackError>,
) -> Result<(), AccessibilityError> {
    // No write has been attempted yet. If the initial identity check fails,
    // return immediately without invoking rollback.
    verify_target("before AXPosition")?;

    // From this point onward, a setter may partially mutate the window,
    // even if the setter itself returns an error.
    let operation = (|| {
        set_position()?;
        verify_target("before AXSize")?;
        set_size()?;
        verify_geometry()
    })();

    match operation {
        Ok(()) => Ok(()),
        Err(error) => match rollback() {
            Ok(()) => Err(error),
            Err(rollback) => Err(AccessibilityError::RollbackFailed {
                operation: Box::new(error),
                rollback,
            }),
        },
    }
}

/// Execute rollback setters only after independently revalidating the target.
///
/// Setter failures do not suppress the next identity check. Identity failures
/// do suppress all subsequent writes. The caller remains responsible for
/// readback, even when this function returns an error.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
fn run_guarded_rollback_setters(
    mut verify_target: impl FnMut(&'static str) -> Result<(), RollbackError>,
    mut set_size: impl FnMut() -> Result<(), AccessibilityError>,
    mut set_position: impl FnMut() -> Result<(), AccessibilityError>,
) -> Result<(), RollbackError> {
    let mut failures = Vec::new();

    if let Err(error) = verify_target("before AXSize rollback") {
        return Err(RollbackError::new(
            "guarding rollback setters",
            format!(
                "AXSize=not_attempted; AXPosition=not_attempted; identity validation failed before first write: {error}"
            ),
        ));
    }

    match set_size() {
        Ok(()) => {}
        Err(error) => failures.push(format!("AXSize setter failed: {error}")),
    }

    // Revalidate independently after the first setter. A successful check
    // before AXSize is not authorization to write AXPosition later.
    if let Err(error) = verify_target("before AXPosition rollback") {
        failures.push(format!(
            "AXPosition=not_attempted; identity validation failed: {error}"
        ));

        return Err(RollbackError::new(
            "guarding rollback setters",
            format!(
                "AXSize=attempted; AXPosition=not_attempted; {}",
                failures.join("; ")
            ),
        ));
    }

    match set_position() {
        Ok(()) => {}
        Err(error) => failures.push(format!("AXPosition setter failed: {error}")),
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(RollbackError::new(
            "guarding rollback setters",
            format!(
                "AXSize=attempted; AXPosition=attempted; {}",
                failures.join("; ")
            ),
        ))
    }
}

/// Match a window during rollback using its unique title within the
/// already-scoped process AXWindows collection.
///
/// Unlike normal forward matching, rollback cannot require AX geometry to
/// match CoreGraphics geometry: a failed setter may have partially changed
/// the window. The caller must independently revalidate the CoreGraphics
/// Window ID, PID, owner and title before using the returned transient index.
/// Duplicate titles and invalid AX geometry are still rejected.
#[allow(dead_code)]
fn match_accessibility_window_for_rollback(
    expected_title: Option<&str>,
    candidates: &[AccessibilityWindow],
) -> Result<usize, AccessibilityError> {
    let title = expected_title
        .filter(|title| !title.is_empty())
        .ok_or(AccessibilityError::WindowIdentityUnavailable)?;

    let matches: Vec<&AccessibilityWindow> = candidates
        .iter()
        .filter(|candidate| candidate.title.as_deref() == Some(title))
        .collect();

    match matches.as_slice() {
        [] => Err(AccessibilityError::WindowNotFound),
        [candidate] => {
            let bounds = candidate
                .bounds
                .as_ref()
                .ok_or(AccessibilityError::InvalidWindowBounds)?;

            if !valid_window_bounds(bounds) {
                return Err(AccessibilityError::InvalidWindowBounds);
            }

            Ok(candidate.index)
        }
        _ => Err(AccessibilityError::AmbiguousWindowMatch(matches.len())),
    }
}

/// Match a CoreGraphics-discovered window to the current Accessibility
/// enumeration for the same process.
///
/// The returned index is transient and must never be persisted across
/// Accessibility enumerations. Matching requires an exact, non-empty title
/// and geometry within the configured logical-point tolerance.
///
/// Ambiguous matches are rejected rather than guessed.
pub fn match_accessibility_window(
    discovered: &DiscoveredWindow,
    candidates: &[AccessibilityWindow],
) -> Result<usize, AccessibilityError> {
    if discovered.title.as_deref().is_none_or(str::is_empty)
        || !valid_window_bounds(&discovered.bounds)
    {
        return Err(AccessibilityError::WindowIdentityUnavailable);
    }

    let title = discovered.title.as_deref().unwrap();

    let matches: Vec<usize> = candidates
        .iter()
        .filter(|candidate| {
            candidate.title.as_deref() == Some(title)
                && candidate
                    .bounds
                    .as_ref()
                    .is_some_and(|bounds| bounds_match(&discovered.bounds, bounds))
        })
        .map(|candidate| candidate.index)
        .collect();

    match matches.as_slice() {
        [index] => Ok(*index),
        [] => Err(AccessibilityError::WindowNotFound),
        _ => Err(AccessibilityError::AmbiguousWindowMatch(matches.len())),
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::mem::MaybeUninit;

    type CFIndex = isize;
    type CFTypeID = usize;
    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFArrayRef = *const c_void;
    type AXUIElementRef = *const c_void;
    type AXValueRef = *const c_void;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const MAX_AX_WINDOWS: isize = 32;

    const K_AX_VALUE_TYPE_CG_POINT: u32 = 1;
    const K_AX_VALUE_TYPE_CG_SIZE: u32 = 2;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> u8;

        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;

        fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> i32;

        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: *mut CFTypeRef,
        ) -> i32;
        #[allow(dead_code)]
        fn AXUIElementIsAttributeSettable(
            element: AXUIElementRef,
            attribute: CFStringRef,
            settable: *mut u8,
        ) -> i32;
        #[allow(dead_code)]
        fn AXUIElementSetAttributeValue(
            element: AXUIElementRef,
            attribute: CFStringRef,
            value: CFTypeRef,
        ) -> i32;
        #[allow(dead_code)]
        fn AXValueCreate(value_type: u32, value: *const c_void) -> AXValueRef;

        fn AXValueGetType(value: AXValueRef) -> u32;

        fn AXValueGetTypeID() -> CFTypeID;

        fn AXValueGetValue(value: AXValueRef, value_type: u32, output: *mut c_void) -> u8;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: CFTypeRef);

        fn CFGetTypeID(value: CFTypeRef) -> CFTypeID;

        fn CFArrayGetTypeID() -> CFTypeID;

        fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;

        fn CFArrayGetValueAtIndex(array: CFArrayRef, index: CFIndex) -> *const c_void;

        fn CFStringCreateWithCString(
            allocator: *const c_void,
            string: *const c_char,
            encoding: u32,
        ) -> CFStringRef;

        fn CFStringGetTypeID() -> CFTypeID;

        fn CFStringGetLength(string: CFStringRef) -> CFIndex;

        fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;

        fn CFStringGetCString(
            string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: CFIndex,
            encoding: u32,
        ) -> u8;
    }

    struct OwnedCf(NonNull<c_void>);

    impl OwnedCf {
        unsafe fn from_raw(value: CFTypeRef) -> Option<Self> {
            NonNull::new(value as *mut c_void).map(Self)
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0.as_ptr()
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            unsafe {
                CFRelease(self.as_ptr());
            }
        }
    }

    fn create_attribute(name: &'static [u8]) -> Option<OwnedCf> {
        let value = unsafe {
            CFStringCreateWithCString(
                ptr::null(),
                name.as_ptr() as *const c_char,
                K_CF_STRING_ENCODING_UTF8,
            )
        };

        unsafe { OwnedCf::from_raw(value) }
    }

    const AX_MESSAGING_TIMEOUT_SECONDS: f32 = 0.5;

    fn set_element_messaging_timeout(
        element: AXUIElementRef,
        operation: &'static str,
    ) -> Result<(), AccessibilityError> {
        let code = unsafe { AXUIElementSetMessagingTimeout(element, AX_MESSAGING_TIMEOUT_SECONDS) };

        if code != 0 {
            return Err(AccessibilityError::AxCall { operation, code });
        }

        Ok(())
    }

    fn copy_attribute(
        element: AXUIElementRef,
        attribute: &OwnedCf,
        operation: &'static str,
    ) -> Result<OwnedCf, AccessibilityError> {
        let mut value: CFTypeRef = ptr::null();

        let result =
            unsafe { AXUIElementCopyAttributeValue(element, attribute.as_ptr(), &mut value) };

        if result != 0 {
            if !value.is_null() {
                unsafe {
                    CFRelease(value);
                }
            }

            return Err(AccessibilityError::AxCall {
                operation,
                code: result,
            });
        }

        unsafe {
            OwnedCf::from_raw(value).ok_or(AccessibilityError::InvalidReturnedType(operation))
        }
    }

    fn cf_string_to_string(value: CFTypeRef) -> Option<String> {
        unsafe {
            if CFGetTypeID(value) != CFStringGetTypeID() {
                return None;
            }

            let length = CFStringGetLength(value);
            let capacity = CFStringGetMaximumSizeForEncoding(length, K_CF_STRING_ENCODING_UTF8);

            if capacity < 0 {
                return None;
            }

            let buffer_size = usize::try_from(capacity)
                .ok()
                .and_then(|size| size.checked_add(1))
                .and_then(|size| CFIndex::try_from(size).ok().map(|cf_size| (size, cf_size)));

            let Some((buffer_size, cf_buffer_size)) = buffer_size else {
                return None;
            };

            let mut buffer = vec![0u8; buffer_size];

            let success = CFStringGetCString(
                value,
                buffer.as_mut_ptr() as *mut c_char,
                cf_buffer_size,
                K_CF_STRING_ENCODING_UTF8,
            );

            if success == 0 {
                return None;
            }

            CStr::from_ptr(buffer.as_ptr() as *const c_char)
                .to_str()
                .ok()
                .map(str::to_owned)
        }
    }

    fn read_point(value: CFTypeRef) -> Option<CGPoint> {
        unsafe {
            if CFGetTypeID(value) != AXValueGetTypeID()
                || AXValueGetType(value) != K_AX_VALUE_TYPE_CG_POINT
            {
                return None;
            }

            let mut point = MaybeUninit::<CGPoint>::uninit();

            if AXValueGetValue(
                value,
                K_AX_VALUE_TYPE_CG_POINT,
                point.as_mut_ptr() as *mut c_void,
            ) == 0
            {
                return None;
            }

            Some(point.assume_init())
        }
    }

    fn read_size(value: CFTypeRef) -> Option<CGSize> {
        unsafe {
            if CFGetTypeID(value) != AXValueGetTypeID()
                || AXValueGetType(value) != K_AX_VALUE_TYPE_CG_SIZE
            {
                return None;
            }

            let mut size = MaybeUninit::<CGSize>::uninit();

            if AXValueGetValue(
                value,
                K_AX_VALUE_TYPE_CG_SIZE,
                size.as_mut_ptr() as *mut c_void,
            ) == 0
            {
                return None;
            }

            Some(size.assume_init())
        }
    }

    #[allow(dead_code)]
    fn attribute_is_settable(
        element: AXUIElementRef,
        attribute: &OwnedCf,
        name: &'static str,
    ) -> Result<(), AccessibilityError> {
        let mut settable = 0u8;
        let result =
            unsafe { AXUIElementIsAttributeSettable(element, attribute.as_ptr(), &mut settable) };

        if result != 0 {
            return Err(AccessibilityError::AxCall {
                operation: name,
                code: result,
            });
        }

        if settable == 0 {
            return Err(AccessibilityError::AttributeNotSettable(name));
        }

        Ok(())
    }

    #[allow(dead_code)]
    fn set_ax_value(
        element: AXUIElementRef,
        attribute: &OwnedCf,
        value_type: u32,
        value: *const c_void,
        operation: &'static str,
    ) -> Result<(), AccessibilityError> {
        let value = unsafe { OwnedCf::from_raw(AXValueCreate(value_type, value)) }
            .ok_or(AccessibilityError::ValueCreationFailed(operation))?;

        let result =
            unsafe { AXUIElementSetAttributeValue(element, attribute.as_ptr(), value.as_ptr()) };

        if result != 0 {
            return Err(AccessibilityError::AxCall {
                operation,
                code: result,
            });
        }

        Ok(())
    }

    #[allow(dead_code)]
    fn set_point(
        element: AXUIElementRef,
        attribute: &OwnedCf,
        point: CGPoint,
    ) -> Result<(), AccessibilityError> {
        set_ax_value(
            element,
            attribute,
            K_AX_VALUE_TYPE_CG_POINT,
            &point as *const CGPoint as *const c_void,
            "AXPosition",
        )
    }

    #[allow(dead_code)]
    fn set_size(
        element: AXUIElementRef,
        attribute: &OwnedCf,
        size: CGSize,
    ) -> Result<(), AccessibilityError> {
        set_ax_value(
            element,
            attribute,
            K_AX_VALUE_TYPE_CG_SIZE,
            &size as *const CGSize as *const c_void,
            "AXSize",
        )
    }

    #[allow(dead_code)]
    fn restore_bounds(
        element: AXUIElementRef,
        position_attribute: &OwnedCf,
        size_attribute: &OwnedCf,
        old_position: CGPoint,
        old_size: CGSize,
        verify_target: impl FnMut(&'static str) -> Result<(), RollbackError>,
    ) -> Result<(), RollbackError> {
        let mut failures = Vec::new();

        // Each write has its own identity gate. A setter failure still allows
        // the next write to be considered, but an identity failure is a hard
        // stop. Readbacks below remain read-only and are always attempted.
        if let Err(error) = run_guarded_rollback_setters(
            verify_target,
            || set_size(element, size_attribute, old_size),
            || set_point(element, position_attribute, old_position),
        ) {
            failures.push(error.to_string());
        }

        // Always attempt both readbacks, even if a setter failed or was
        // skipped because the target identity could not be revalidated.
        let restored_position =
            match copy_attribute(element, position_attribute, "verifying restored AXPosition") {
                Ok(value) => match read_point(value.as_ptr()) {
                    Some(position) => Some(position),
                    None => {
                        failures.push(
                            "AXPosition readback returned an invalid or unexpected AXValue"
                                .to_owned(),
                        );
                        None
                    }
                },
                Err(error) => {
                    failures.push(format!("AXPosition readback failed: {error}"));
                    None
                }
            };

        let restored_size =
            match copy_attribute(element, size_attribute, "verifying restored AXSize") {
                Ok(value) => match read_size(value.as_ptr()) {
                    Some(size) => Some(size),
                    None => {
                        failures.push(
                            "AXSize readback returned an invalid or unexpected AXValue".to_owned(),
                        );
                        None
                    }
                },
                Err(error) => {
                    failures.push(format!("AXSize readback failed: {error}"));
                    None
                }
            };

        // Geometry can only be compared when both components were read.
        if let (Some(position), Some(size)) = (restored_position, restored_size) {
            let actual = WindowBounds {
                x: position.x,
                y: position.y,
                width: size.width,
                height: size.height,
            };

            let expected = WindowBounds {
                x: old_position.x,
                y: old_position.y,
                width: old_size.width,
                height: old_size.height,
            };

            if !geometry_matches(&actual, &expected) {
                failures.push(format!(
                    "geometry mismatch: actual=({:.2},{:.2},{:.2},{:.2}), \
                     expected=({:.2},{:.2},{:.2},{:.2}), \
                     delta=({:.2},{:.2},{:.2},{:.2})",
                    actual.x,
                    actual.y,
                    actual.width,
                    actual.height,
                    expected.x,
                    expected.y,
                    expected.width,
                    expected.height,
                    actual.x - expected.x,
                    actual.y - expected.y,
                    actual.width - expected.width,
                    actual.height - expected.height,
                ));
            }
        }

        if !failures.is_empty() {
            return Err(RollbackError::new(
                "restoring and verifying AX bounds",
                failures.join("; "),
            ));
        }

        Ok(())
    }

    /// Reacquire the window through fresh CoreGraphics and Accessibility
    /// snapshots before restoring its original geometry. Never reuse the
    /// AXUIElementRef selected by the failed forward operation.
    #[allow(dead_code)]
    fn restore_bounds_safely(
        pid: u32,
        expected: &DiscoveredWindow,
        old_position: CGPoint,
        old_size: CGSize,
    ) -> Result<(), RollbackError> {
        run_ax_then_always_verify_cg(
            || -> Result<(), RollbackError> {
                if pid == 0 {
                    return Err(RollbackError::new(
                        "validating rollback PID",
                        "PID must be greater than zero",
                    ));
                }

                if pid > i32::MAX as u32 {
                    return Err(RollbackError::new(
                        "validating rollback PID",
                        format!("PID {pid} exceeds the supported macOS process ID range"),
                    ));
                }

                if pid != expected.pid {
                    return Err(RollbackError::new(
                        "validating rollback PID",
                        format!("PID mismatch: supplied={pid}, expected={}", expected.pid),
                    ));
                }

                let current_windows =
                    crate::window_discovery::discover_windows().map_err(|error| {
                        RollbackError::new(
                            "rediscovering window before rollback",
                            error.to_string(),
                        )
                    })?;

                verify_fresh_window_identity_only(expected, &current_windows).map_err(|error| {
                    RollbackError::new(
                        "revalidating window identity before rollback",
                        error.to_string(),
                    )
                })?;

                let application =
                    unsafe { OwnedCf::from_raw(AXUIElementCreateApplication(pid as i32)) }
                        .ok_or_else(|| {
                            RollbackError::new(
                                "creating Accessibility application for rollback",
                                "required value was unavailable",
                            )
                        })?;

                set_element_messaging_timeout(
                    application.as_ptr(),
                    "setting AX application messaging timeout for rollback",
                )
                .map_err(|error| {
                    RollbackError::from_accessibility(
                        "setting AX application messaging timeout for rollback",
                        error,
                    )
                })?;

                let windows_attribute = create_attribute(b"AXWindows\0").ok_or_else(|| {
                    RollbackError::new(
                        "creating AXWindows attribute",
                        "required value was unavailable",
                    )
                })?;
                let title_attribute = create_attribute(b"AXTitle\0").ok_or_else(|| {
                    RollbackError::new(
                        "creating AXTitle attribute",
                        "required value was unavailable",
                    )
                })?;
                let position_attribute = create_attribute(b"AXPosition\0").ok_or_else(|| {
                    RollbackError::new(
                        "creating AXPosition attribute",
                        "required value was unavailable",
                    )
                })?;
                let size_attribute = create_attribute(b"AXSize\0").ok_or_else(|| {
                    RollbackError::new(
                        "creating AXSize attribute",
                        "required value was unavailable",
                    )
                })?;

                // Revalidate stable identity once more immediately before restoration.
                let latest_windows =
                    crate::window_discovery::discover_windows().map_err(|error| {
                        RollbackError::new(
                            "rechecking window identity before rollback",
                            error.to_string(),
                        )
                    })?;

                verify_fresh_window_identity_only(expected, &latest_windows).map_err(|error| {
                    RollbackError::new(
                        "rechecking window identity before rollback",
                        error.to_string(),
                    )
                })?;

                let latest_window = latest_windows
                    .iter()
                    .find(|window| window.window_id == expected.window_id)
                    .ok_or_else(|| {
                        RollbackError::new(
                            "finding latest window before rollback",
                            "required value was unavailable",
                        )
                    })?;

                // Acquire AXWindows only after the latest CoreGraphics identity check.
                // Keep this array alive while using its borrowed AXUIElement.
                let windows = copy_attribute(
                    application.as_ptr(),
                    &windows_attribute,
                    "AXWindows before rollback",
                )
                .map_err(|error| {
                    RollbackError::new("reading AXWindows before rollback", error.to_string())
                })?;

                unsafe {
                    if CFGetTypeID(windows.as_ptr()) != CFArrayGetTypeID() {
                        return Err(RollbackError::new(
                            "validating AXWindows before rollback",
                            "validating AXWindows before rollback",
                        ));
                    }
                }

                let count = unsafe { CFArrayGetCount(windows.as_ptr()) };
                if count < 0 {
                    return Err(RollbackError::new(
                        "counting AXWindows before rollback",
                        "counting AXWindows before rollback",
                    ));
                }

                let mut candidates = Vec::with_capacity(count as usize);
                let mut rollback_candidate_diagnostics = Vec::with_capacity(count as usize);

                for index in 0..count {
                    let element = unsafe {
                        CFArrayGetValueAtIndex(windows.as_ptr(), index) as AXUIElementRef
                    };

                    if element.is_null() {
                        rollback_candidate_diagnostics.push(format!("index={index} element=null"));
                        continue;
                    }

                    set_element_messaging_timeout(
                        element,
                        "setting AX window messaging timeout for rollback",
                    )
                    .map_err(|error| {
                        RollbackError::from_accessibility(
                            "setting AX window messaging timeout for rollback",
                            error,
                        )
                    })?;

                    let title_result =
                        copy_attribute(element, &title_attribute, "AXTitle before rollback");
                    let (title, title_diagnostic) = match title_result {
                        Ok(value) => match cf_string_to_string(value.as_ptr()) {
                            Some(title) => {
                                let diagnostic = format!("title={title:?}");
                                (Some(title), diagnostic)
                            }
                            None => (None, "title_decode_failed".to_owned()),
                        },
                        Err(error) => (None, format!("title_read_error={error}")),
                    };

                    let position_result =
                        copy_attribute(element, &position_attribute, "AXPosition before rollback");
                    let (position, position_diagnostic) = match position_result {
                        Ok(value) => match read_point(value.as_ptr()) {
                            Some(position) => (
                                Some(position),
                                format!("position=({:.1},{:.1})", position.x, position.y),
                            ),
                            None => (None, "position_decode_failed".to_owned()),
                        },
                        Err(error) => (None, format!("position_read_error={error}")),
                    };

                    let size_result =
                        copy_attribute(element, &size_attribute, "AXSize before rollback");
                    let (size, size_diagnostic) = match size_result {
                        Ok(value) => match read_size(value.as_ptr()) {
                            Some(size) => (
                                Some(size),
                                format!("size=({:.1},{:.1})", size.width, size.height),
                            ),
                            None => (None, "size_decode_failed".to_owned()),
                        },
                        Err(error) => (None, format!("size_read_error={error}")),
                    };

                    let bounds = match (position, size) {
                        (Some(position), Some(size)) => Some(WindowBounds {
                            x: position.x,
                            y: position.y,
                            width: size.width,
                            height: size.height,
                        }),
                        _ => None,
                    };

                    rollback_candidate_diagnostics.push(format!(
                        "index={} {} {} {}",
                        index, title_diagnostic, position_diagnostic, size_diagnostic
                    ));

                    candidates.push(AccessibilityWindow {
                        index: index as usize,
                        title,
                        bounds,
                    });
                }

                let selected_index = match_accessibility_window_for_rollback(
            latest_window.title.as_deref(),
            &candidates,
        )
        .map_err(|error| {
            eprintln!(
                "[RollbackDiagnostic] expected_title={:?} AX_count={} candidate_count={} match_error={}",
                latest_window.title,
                count,
                candidates.len(),
                error
            );

            for diagnostic in &rollback_candidate_diagnostics {
                eprintln!("[RollbackDiagnostic] {diagnostic}");
            }

            RollbackError::from_accessibility(
                "matching rollback Accessibility window",
                error,
            )
        })?;

                if selected_index >= count as usize {
                    return Err(RollbackError::new(
                        "validating rollback Accessibility index",
                        "validating rollback Accessibility index",
                    ));
                }

                let element = unsafe {
                    CFArrayGetValueAtIndex(windows.as_ptr(), selected_index as CFIndex)
                        as AXUIElementRef
                };

                if element.is_null() {
                    return Err(RollbackError::new(
                        "getting fresh Accessibility element for rollback",
                        "getting fresh Accessibility element for rollback",
                    ));
                }

                let current_title_value = copy_attribute(
                    element,
                    &title_attribute,
                    "rechecking AXTitle before rollback",
                )
                .map_err(|error| {
                    RollbackError::new("reading AXTitle before rollback", error.to_string())
                })?;

                let current_title =
                    cf_string_to_string(current_title_value.as_ptr()).ok_or_else(|| {
                        RollbackError::new(
                            "decoding AXTitle before rollback",
                            "required value was unavailable",
                        )
                    })?;

                if Some(current_title.as_str()) != latest_window.title.as_deref() {
                    return Err(RollbackError::new(
                        "revalidating Accessibility title before rollback",
                        "revalidating Accessibility title before rollback",
                    ));
                }

                let current_position_value = copy_attribute(
                    element,
                    &position_attribute,
                    "rechecking AXPosition before rollback",
                )
                .map_err(|error| {
                    RollbackError::new("reading AXPosition before rollback", error.to_string())
                })?;

                let current_size_value = copy_attribute(
                    element,
                    &size_attribute,
                    "rechecking AXSize before rollback",
                )
                .map_err(|error| {
                    RollbackError::new("reading AXSize before rollback", error.to_string())
                })?;

                let current_position =
                    read_point(current_position_value.as_ptr()).ok_or_else(|| {
                        RollbackError::new(
                            "decoding AXPosition before rollback",
                            "required value was unavailable",
                        )
                    })?;
                let current_size = read_size(current_size_value.as_ptr()).ok_or_else(|| {
                    RollbackError::new(
                        "decoding AXSize before rollback",
                        "required value was unavailable",
                    )
                })?;

                let current_bounds = WindowBounds {
                    x: current_position.x,
                    y: current_position.y,
                    width: current_size.width,
                    height: current_size.height,
                };

                // During rollback, AX and CoreGraphics may temporarily report
                // different geometries after a partially applied setter. Identity
                // has been revalidated independently; require readable, valid AX
                // geometry, but do not require it to match the CG snapshot here.
                if !valid_window_bounds(&current_bounds) {
                    return Err(RollbackError::new(
                        "validating Accessibility geometry before rollback",
                        "validating Accessibility geometry before rollback",
                    ));
                }

                attribute_is_settable(element, &position_attribute, "AXPosition").map_err(
                    |error| {
                        RollbackError::new(
                            "checking AXPosition settable before rollback",
                            error.to_string(),
                        )
                    },
                )?;
                attribute_is_settable(element, &size_attribute, "AXSize").map_err(|error| {
                    RollbackError::new(
                        "checking AXSize settable before rollback",
                        error.to_string(),
                    )
                })?;

                let verify_rollback_target = |stage: &'static str| -> Result<(), RollbackError> {
                    // CoreGraphics has no direct stable identifier that maps to
                    // this AXUIElement. Recheck the discovered Window ID, PID,
                    // owner and title, then independently re-read this element's
                    // title. This narrows, but cannot eliminate, the cross-API
                    // time-of-check/time-of-use race.
                    let fresh_windows = crate::window_discovery::discover_windows()
                        .map_err(|error| RollbackError::new(stage, error.to_string()))?;

                    verify_fresh_window_identity_only(expected, &fresh_windows)
                        .map_err(|error| RollbackError::from_accessibility(stage, error))?;

                    let title_value = copy_attribute(
                        element,
                        &title_attribute,
                        "revalidating AXTitle immediately before rollback write",
                    )
                    .map_err(|error| RollbackError::new(stage, error.to_string()))?;

                    let title = cf_string_to_string(title_value.as_ptr()).ok_or_else(|| {
                        RollbackError::new(
                            stage,
                            "AXTitle could not be decoded immediately before rollback write",
                        )
                    })?;

                    if Some(title.as_str()) != expected.title.as_deref() {
                        return Err(RollbackError::new(
                            stage,
                            format!(
                                "AXTitle changed immediately before rollback write: expected={:?}, actual={:?}",
                                expected.title, title
                            ),
                        ));
                    }

                    Ok(())
                };

                // Return the AX restoration result from this closure.
                // The outer function will always perform final CG verification.
                restore_bounds(
                    element,
                    &position_attribute,
                    &size_attribute,
                    old_position,
                    old_size,
                    verify_rollback_target,
                )
            },
            || -> Result<(), RollbackError> {
                // Verify both stable identity and restored CoreGraphics geometry.
                let restored_windows =
                    crate::window_discovery::discover_windows().map_err(|error| {
                        RollbackError::new("verifying window after rollback", error.to_string())
                    })?;

                verify_fresh_window_identity_only(expected, &restored_windows).map_err(
                    |error| {
                        RollbackError::new(
                            "verifying window identity after rollback",
                            error.to_string(),
                        )
                    },
                )?;

                let restored_window = restored_windows
                    .iter()
                    .find(|window| window.window_id == expected.window_id)
                    .ok_or_else(|| {
                        RollbackError::new(
                            "finding window after rollback",
                            "required value was unavailable",
                        )
                    })?;

                let original_bounds = WindowBounds {
                    x: old_position.x,
                    y: old_position.y,
                    width: old_size.width,
                    height: old_size.height,
                };

                if !bounds_match(&original_bounds, &restored_window.bounds) {
                    return Err(RollbackError::new(
                        "verifying restored CoreGraphics geometry",
                        "restored CoreGraphics geometry does not match original bounds",
                    ));
                }

                Ok(())
            },
        )
    }

    #[allow(dead_code)]
    pub fn set_window_bounds(
        pid: u32,
        discovered: &DiscoveredWindow,
        desired: &WindowBounds,
    ) -> Result<(), AccessibilityError> {
        if pid == 0 || pid > i32::MAX as u32 {
            return Err(AccessibilityError::InvalidPid);
        }

        if discovered.pid != pid {
            return Err(AccessibilityError::ProcessMismatch {
                expected: discovered.pid,
                actual: pid,
            });
        }

        if !valid_window_bounds(desired) {
            return Err(AccessibilityError::InvalidWindowBounds);
        }

        if !is_trusted() {
            return Err(AccessibilityError::PermissionDenied);
        }

        let application = unsafe { OwnedCf::from_raw(AXUIElementCreateApplication(pid as i32)) }
            .ok_or(AccessibilityError::ApplicationUnavailable)?;

        set_element_messaging_timeout(
            application.as_ptr(),
            "setting application AX messaging timeout for window mutation",
        )?;

        let windows_attribute =
            create_attribute(b"AXWindows\0").ok_or(AccessibilityError::ApplicationUnavailable)?;
        let title_attribute =
            create_attribute(b"AXTitle\0").ok_or(AccessibilityError::ApplicationUnavailable)?;
        let position_attribute =
            create_attribute(b"AXPosition\0").ok_or(AccessibilityError::ApplicationUnavailable)?;
        let size_attribute =
            create_attribute(b"AXSize\0").ok_or(AccessibilityError::ApplicationUnavailable)?;

        // Keep this AXWindows array alive until all operations on the
        // selected borrowed AXUIElement have completed.
        let windows = copy_attribute(application.as_ptr(), &windows_attribute, "AXWindows")?;

        unsafe {
            if CFGetTypeID(windows.as_ptr()) != CFArrayGetTypeID() {
                return Err(AccessibilityError::InvalidReturnedType("AXWindows"));
            }
        }

        let count = unsafe { CFArrayGetCount(windows.as_ptr()) };
        if count < 0 {
            return Err(AccessibilityError::InvalidReturnedType("AXWindows"));
        }

        let mut candidates = Vec::with_capacity(count as usize);

        for index in 0..count {
            let element =
                unsafe { CFArrayGetValueAtIndex(windows.as_ptr(), index) as AXUIElementRef };

            if element.is_null() {
                continue;
            }

            set_element_messaging_timeout(
                element,
                "setting window AX messaging timeout for window mutation",
            )?;

            let title = copy_attribute(element, &title_attribute, "AXTitle")
                .ok()
                .and_then(|value| cf_string_to_string(value.as_ptr()));

            let position = copy_attribute(element, &position_attribute, "AXPosition")
                .ok()
                .and_then(|value| read_point(value.as_ptr()));

            let size = copy_attribute(element, &size_attribute, "AXSize")
                .ok()
                .and_then(|value| read_size(value.as_ptr()));

            let bounds = match (position, size) {
                (Some(position), Some(size)) => Some(WindowBounds {
                    x: position.x,
                    y: position.y,
                    width: size.width,
                    height: size.height,
                }),
                _ => None,
            };

            candidates.push(AccessibilityWindow {
                index: index as usize,
                title,
                bounds,
            });
        }

        let selected_index = match_accessibility_window(discovered, &candidates)?;

        if selected_index >= count as usize {
            return Err(AccessibilityError::WindowNotFound);
        }

        let element = unsafe {
            CFArrayGetValueAtIndex(windows.as_ptr(), selected_index as CFIndex) as AXUIElementRef
        };

        if element.is_null() {
            return Err(AccessibilityError::WindowNotFound);
        }

        // Check both attributes before changing either one.
        attribute_is_settable(element, &position_attribute, "AXPosition")?;
        attribute_is_settable(element, &size_attribute, "AXSize")?;

        let new_position = CGPoint {
            x: desired.x,
            y: desired.y,
        };
        let new_size = CGSize {
            width: desired.width,
            height: desired.height,
        };

        // Re-discover immediately before the first write. This narrows the
        // race between initial discovery and Accessibility mutation.
        let current_windows = crate::window_discovery::discover_windows()
            .map_err(|_| AccessibilityError::WindowDiscoveryFailed)?;
        verify_fresh_window_identity(discovered, &current_windows)?;

        // CoreGraphics validates the Window ID/PID/owner. Re-read the same
        // selected AX element as a second, independent identity check.
        let current_title_value = copy_attribute(element, &title_attribute, "rechecking AXTitle")?;
        let current_title = cf_string_to_string(current_title_value.as_ptr())
            .ok_or(AccessibilityError::WindowIdentityUnavailable)?;

        if Some(current_title.as_str()) != discovered.title.as_deref() {
            return Err(AccessibilityError::WindowIdentityChanged(
                "Accessibility title",
            ));
        }

        let current_position_value =
            copy_attribute(element, &position_attribute, "rechecking AXPosition")?;
        let current_size_value = copy_attribute(element, &size_attribute, "rechecking AXSize")?;

        let current_position = read_point(current_position_value.as_ptr())
            .ok_or(AccessibilityError::InvalidReturnedType("AXPosition"))?;
        let current_size = read_size(current_size_value.as_ptr())
            .ok_or(AccessibilityError::InvalidReturnedType("AXSize"))?;

        let current_bounds = WindowBounds {
            x: current_position.x,
            y: current_position.y,
            width: current_size.width,
            height: current_size.height,
        };

        if !bounds_match(&discovered.bounds, &current_bounds) {
            return Err(AccessibilityError::WindowIdentityChanged(
                "Accessibility geometry",
            ));
        }

        // Capture the final verified geometry as the rollback baseline.
        let old_position = current_position;
        let old_size = current_size;

        let mut verify_forward_target = |stage: &'static str| -> Result<(), AccessibilityError> {
            let fresh_windows = crate::window_discovery::discover_windows()
                .map_err(|_| AccessibilityError::WindowDiscoveryFailed)?;

            verify_fresh_window_identity_only(discovered, &fresh_windows)?;

            let title_value = copy_attribute(
                element,
                &title_attribute,
                "revalidating AXTitle before forward write",
            )?;

            let title = cf_string_to_string(title_value.as_ptr())
                .ok_or(AccessibilityError::WindowIdentityUnavailable)?;

            if Some(title.as_str()) != discovered.title.as_deref() {
                return Err(AccessibilityError::WindowIdentityChanged(
                    "Accessibility title",
                ));
            }

            let _ = stage;
            Ok(())
        };

        run_guarded_window_transaction(
            &mut verify_forward_target,
            || set_point(element, &position_attribute, new_position),
            || set_size(element, &size_attribute, new_size),
            || {
                let position_value = copy_attribute(element, &position_attribute, "AXPosition")?;
                let size_value = copy_attribute(element, &size_attribute, "AXSize")?;

                let position = read_point(position_value.as_ptr())
                    .ok_or(AccessibilityError::InvalidReturnedType("AXPosition"))?;
                let size = read_size(size_value.as_ptr())
                    .ok_or(AccessibilityError::InvalidReturnedType("AXSize"))?;

                let actual = WindowBounds {
                    x: position.x,
                    y: position.y,
                    width: size.width,
                    height: size.height,
                };

                if !geometry_matches(&actual, desired) {
                    let diagnostic = format!(
                        "actual=({:.2}, {:.2}, {:.2}, {:.2}), expected=({:.2}, {:.2}, {:.2}, {:.2}), delta=({:.2}, {:.2}, {:.2}, {:.2})",
                        actual.x,
                        actual.y,
                        actual.width,
                        actual.height,
                        desired.x,
                        desired.y,
                        desired.width,
                        desired.height,
                        actual.x - desired.x,
                        actual.y - desired.y,
                        actual.width - desired.width,
                        actual.height - desired.height,
                    );

                    return Err(AccessibilityError::VerificationMismatch {
                        actual: diagnostic,
                        expected: "tolerance <= 1.00 logical point per component".to_owned(),
                    });
                }

                Ok(())
            },
            || restore_bounds_safely(pid, discovered, old_position, old_size),
        )
    }

    pub fn is_trusted() -> bool {
        unsafe { AXIsProcessTrusted() != 0 }
    }

    pub fn inspect(pid: u32) -> Result<Vec<AccessibilityWindow>, AccessibilityError> {
        inspect_with_titles(pid, None, None)
    }

    pub fn inspect_with_titles(
        pid: u32,
        expected_titles: Option<&std::collections::HashSet<String>>,
        deadline: Option<std::time::Instant>,
    ) -> Result<Vec<AccessibilityWindow>, AccessibilityError> {
        check_ax_deadline(deadline)?;

        if pid == 0 || pid > i32::MAX as u32 {
            return Err(AccessibilityError::InvalidPid);
        }

        if !run_ax_stage(deadline, || is_trusted())? {
            return Err(AccessibilityError::PermissionDenied);
        }

        let application = run_ax_stage(deadline, || unsafe {
            OwnedCf::from_raw(AXUIElementCreateApplication(pid as i32))
        })?
        .ok_or(AccessibilityError::ApplicationUnavailable)?;

        run_ax_stage(deadline, || {
            set_element_messaging_timeout(
                application.as_ptr(),
                "setting application AX messaging timeout",
            )
        })??;

        let windows_attribute =
            create_attribute(b"AXWindows\0").ok_or(AccessibilityError::ApplicationUnavailable)?;

        let title_attribute =
            create_attribute(b"AXTitle\0").ok_or(AccessibilityError::ApplicationUnavailable)?;

        let position_attribute =
            create_attribute(b"AXPosition\0").ok_or(AccessibilityError::ApplicationUnavailable)?;

        let size_attribute =
            create_attribute(b"AXSize\0").ok_or(AccessibilityError::ApplicationUnavailable)?;

        let windows = run_ax_stage(deadline, || {
            copy_attribute(application.as_ptr(), &windows_attribute, "AXWindows")
        })??;

        let is_array = run_ax_stage(deadline, || unsafe {
            CFGetTypeID(windows.as_ptr()) == CFArrayGetTypeID()
        })?;
        if !is_array {
            return Err(AccessibilityError::InvalidReturnedType("AXWindows"));
        }

        let count = run_ax_stage(deadline, || unsafe { CFArrayGetCount(windows.as_ptr()) })?;

        if count < 0 || count > MAX_AX_WINDOWS {
            return Err(AccessibilityError::InvalidReturnedType(
                "AXWindows (invalid or exceeds maximum count of 32)",
            ));
        }

        let mut results = Vec::with_capacity(count as usize);

        for index in 0..count {
            check_ax_deadline(deadline)?;
            let element = run_ax_stage(deadline, || unsafe {
                CFArrayGetValueAtIndex(windows.as_ptr(), index) as AXUIElementRef
            })?;

            if element.is_null() {
                continue;
            }

            run_ax_stage(deadline, || {
                set_element_messaging_timeout(element, "setting window AX messaging timeout")
            })??;

            let title_result = run_ax_stage(deadline, || {
                copy_attribute(element, &title_attribute, "AXTitle")
            })?;
            let title = title_result
                .ok()
                .and_then(|value| cf_string_to_string(value.as_ptr()));

            let needs_geometry = expected_titles
                .is_none_or(|titles| title.as_ref().is_some_and(|title| titles.contains(title)));

            let (position, size) = if needs_geometry {
                let position_result = run_ax_stage(deadline, || {
                    copy_attribute(element, &position_attribute, "AXPosition")
                })?;
                let position = position_result
                    .ok()
                    .and_then(|value| read_point(value.as_ptr()));

                let size_result = run_ax_stage(deadline, || {
                    copy_attribute(element, &size_attribute, "AXSize")
                })?;
                let size = size_result.ok().and_then(|value| read_size(value.as_ptr()));

                (position, size)
            } else {
                (None, None)
            };

            let bounds = match (position, size) {
                (Some(position), Some(size)) => Some(WindowBounds {
                    x: position.x,
                    y: position.y,
                    width: size.width,
                    height: size.height,
                }),
                _ => None,
            };

            results.push(AccessibilityWindow {
                index: index as usize,
                title,
                bounds,
            });
        }

        Ok(results)
    }
}

pub fn is_accessibility_trusted() -> Result<bool, AccessibilityError> {
    #[cfg(target_os = "macos")]
    {
        Ok(macos::is_trusted())
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err(AccessibilityError::UnsupportedPlatform)
    }
}

// Intentionally retained as a fail-closed mutation boundary.
#[allow(dead_code)]
fn ensure_window_mutation_enabled() -> Result<(), AccessibilityError> {
    // Fail closed. Do not remove this gate until the trusted identity and
    // transaction authorization design has been implemented and reviewed.
    Err(AccessibilityError::WindowMutationDisabled)
}

// Intentionally unavailable until transaction identity authorization is approved.
#[allow(dead_code)]
pub fn set_application_window_bounds(
    pid: u32,
    discovered: &DiscoveredWindow,
    desired: &WindowBounds,
) -> Result<(), AccessibilityError> {
    ensure_window_mutation_enabled()?;

    #[cfg(target_os = "macos")]
    {
        macos::set_window_bounds(pid, discovered, desired)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pid, discovered, desired);
        Err(AccessibilityError::UnsupportedPlatform)
    }
}

/// One-shot, non-cloneable capability credential authorizing a single
/// reversible AX move-and-restore roundtrip on one specific window.
///
/// Global `ensure_window_mutation_enabled()` and `set_application_window_bounds()`
/// remain disabled; this permit is an isolated, single-window-only channel.
pub struct SingleWindowAxPermit {
    window_id: u32,
    pid: u32,
    owner_name: Option<String>,
    title: String,
    original_bounds: WindowBounds,
    target_bounds: WindowBounds,
    expected_identity: Option<crate::window_peer::PeerIdentity>,
    expected_start_time: crate::window_peer::ProcessStartTime,
    consumed: std::sync::atomic::AtomicBool,
}

impl SingleWindowAxPermit {
    pub fn issue(
        window: &DiscoveredWindow,
        target_bounds: WindowBounds,
        expected_identity: Option<crate::window_peer::PeerIdentity>,
        expected_start_time: crate::window_peer::ProcessStartTime,
    ) -> Result<Self, AccessibilityError> {
        if window.window_id == 0 {
            return Err(AccessibilityError::WindowIdentityUnavailable);
        }
        if window.pid == 0 {
            return Err(AccessibilityError::InvalidPid);
        }
        let title = window
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .ok_or(AccessibilityError::WindowIdentityUnavailable)?;
        if !valid_window_bounds(&window.bounds) || !valid_window_bounds(&target_bounds) {
            return Err(AccessibilityError::InvalidWindowBounds);
        }
        if let Some(id) = &expected_identity {
            if id.pid != window.pid {
                return Err(AccessibilityError::ProcessMismatch {
                    expected: window.pid,
                    actual: id.pid,
                });
            }
        }

        Ok(Self {
            window_id: window.window_id,
            pid: window.pid,
            owner_name: window.owner_name.clone(),
            title: title.to_owned(),
            original_bounds: window.bounds.clone(),
            target_bounds,
            expected_identity,
            expected_start_time,
            consumed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub fn window_id(&self) -> u32 {
        self.window_id
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    fn consume_once(&self) -> Result<(), PermittedSingleWindowError> {
        if self
            .consumed
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return Err(PermittedSingleWindowError::PermitAlreadyConsumed);
        }
        Ok(())
    }

    fn to_snapshot(&self) -> Result<crate::window_transaction_adapter::WindowSnapshot, PermittedSingleWindowError> {
        let synthetic = DiscoveredWindow {
            window_id: self.window_id,
            pid: self.pid,
            owner_name: self.owner_name.clone(),
            title: Some(self.title.clone()),
            bounds: self.original_bounds.clone(),
        };
        let mut snap = crate::window_transaction_adapter::WindowSnapshot::new(
            &synthetic,
            self.target_bounds.clone(),
        )
        .map_err(|err| PermittedSingleWindowError::Snapshot(format!("{err:?}")))?;
        snap = snap.with_start_time(self.expected_start_time.clone());
        if let Some(id) = &self.expected_identity {
            snap = snap.with_peer_identity(id.clone());
        }
        Ok(snap)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermittedSingleWindowReport {
    pub window_id: u32,
    pub pid: u32,
    pub transaction_ready: bool,
    pub applied: bool,
    pub post_apply_verified: bool,
    pub rolled_back: bool,
    pub post_rollback_verified: bool,
    pub final_bounds: WindowBounds,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PermittedSingleWindowError {
    PermitAlreadyConsumed,
    Snapshot(String),
    Settle(crate::window_transaction_adapter::WindowSettleError<String>),
    Discovery(String),
    Accessibility(AccessibilityError),
    RollbackFailed {
        apply: Box<crate::window_transaction_adapter::WindowAdapterError<String, AccessibilityError>>,
        rollback:
            Box<crate::window_transaction_adapter::WindowAdapterError<String, AccessibilityError>>,
    },
}

fn map_settle_error<D: std::fmt::Display>(
    err: crate::window_transaction_adapter::WindowSettleError<D>,
) -> crate::window_transaction_adapter::WindowSettleError<String> {
    use crate::window_transaction_adapter::WindowSettleError;
    match err {
        WindowSettleError::InvalidConfig => WindowSettleError::InvalidConfig,
        WindowSettleError::Discovery(d) => WindowSettleError::Discovery(d.to_string()),
        WindowSettleError::AmbiguousWindow {
            window_id,
            count,
            elapsed_ms,
            samples,
        } => WindowSettleError::AmbiguousWindow {
            window_id,
            count,
            elapsed_ms,
            samples,
        },
        WindowSettleError::WindowServerSettleTimeout(diag) => {
            WindowSettleError::WindowServerSettleTimeout(diag)
        }
        WindowSettleError::UnexpectedSettledGeometry(diag) => {
            WindowSettleError::UnexpectedSettledGeometry(diag)
        }
        WindowSettleError::WindowIdentityChanged { reason, diagnostic } => {
            WindowSettleError::WindowIdentityChanged { reason, diagnostic }
        }
        WindowSettleError::WindowDisappeared(diag) => WindowSettleError::WindowDisappeared(diag),
        WindowSettleError::WindowServerGeometryUnstable(diag) => {
            WindowSettleError::WindowServerGeometryUnstable(diag)
        }
    }
}

fn map_adapter_error<D: std::fmt::Display>(
    err: crate::window_transaction_adapter::WindowAdapterError<D, AccessibilityError>,
) -> crate::window_transaction_adapter::WindowAdapterError<String, AccessibilityError> {
    use crate::window_transaction_adapter::WindowAdapterError;
    match err {
        WindowAdapterError::Discovery(d) => WindowAdapterError::Discovery(d.to_string()),
        WindowAdapterError::Snapshot(s) => WindowAdapterError::Snapshot(s),
        WindowAdapterError::Settle(s) => WindowAdapterError::Settle(map_settle_error(s)),
        WindowAdapterError::WindowNotFound { window_id } => {
            WindowAdapterError::WindowNotFound { window_id }
        }
        WindowAdapterError::AmbiguousWindow { window_id, count } => {
            WindowAdapterError::AmbiguousWindow { window_id, count }
        }
        WindowAdapterError::Setter(s) => WindowAdapterError::Setter(s),
    }
}

fn map_single_window_ax_result<D: std::fmt::Display + std::fmt::Debug>(
    res: Result<
        crate::window_transaction_adapter::SingleWindowAxReport,
        crate::window_transaction_adapter::SingleWindowAxError<D, AccessibilityError>,
    >,
) -> Result<PermittedSingleWindowReport, PermittedSingleWindowError> {
    use crate::window_transaction_adapter::{SingleWindowAxError, WindowAdapterError};
    match res {
        Ok(report) => Ok(PermittedSingleWindowReport {
            window_id: report.window_id,
            pid: report.pid,
            transaction_ready: false,
            applied: report.applied,
            post_apply_verified: report.post_apply_verified,
            rolled_back: report.rolled_back,
            post_rollback_verified: report.post_rollback_verified,
            final_bounds: report.final_bounds,
        }),
        Err(SingleWindowAxError::RollbackFailed {
            apply_error,
            rollback_error,
        }) => Err(PermittedSingleWindowError::RollbackFailed {
            apply: Box::new(map_adapter_error(apply_error)),
            rollback: Box::new(map_adapter_error(rollback_error)),
        }),
        Err(SingleWindowAxError::Adapter(WindowAdapterError::Discovery(err))) => {
            Err(PermittedSingleWindowError::Discovery(err.to_string()))
        }
        Err(SingleWindowAxError::Adapter(WindowAdapterError::Setter(err))) => {
            Err(PermittedSingleWindowError::Accessibility(err))
        }
        Err(SingleWindowAxError::Adapter(WindowAdapterError::Settle(err))) => {
            Err(PermittedSingleWindowError::Settle(map_settle_error(err)))
        }
        Err(SingleWindowAxError::Adapter(other)) => {
            Err(PermittedSingleWindowError::Snapshot(format!("{other:?}")))
        }
        Err(SingleWindowAxError::InvalidWindowCount(n)) => {
            Err(PermittedSingleWindowError::Snapshot(format!(
                "invalid window count: {n}"
            )))
        }
    }
}

/// Executes a one-shot, reversible single-window AX move-and-restore roundtrip
/// using an explicit `SingleWindowAxPermit`. Global `ensure_window_mutation_enabled()`
/// remains disabled for all non-permitted callers.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn execute_permitted_single_window_roundtrip(
    permit: SingleWindowAxPermit,
    expected_identity: Option<crate::window_peer::PeerIdentity>,
) -> Result<PermittedSingleWindowReport, PermittedSingleWindowError> {
    execute_permitted_single_window_roundtrip_with_ops(
        permit,
        crate::window_discovery::discover_windows,
        move |pid| {
            (
                expected_identity.clone().filter(|id| id.pid == pid),
                crate::window_peer::process_start_time(pid).ok(),
            )
        },
        macos::set_window_bounds,
    )
}

/// Executes a one-shot permitted single-window restore (move to `target_bounds` without
/// bouncing back), used strictly for targeted recovery when a roundtrip stopped at target.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn execute_permitted_single_window_restore(
    permit: SingleWindowAxPermit,
    expected_identity: Option<crate::window_peer::PeerIdentity>,
) -> Result<PermittedSingleWindowReport, PermittedSingleWindowError> {
    permit.consume_once()?;
    let snapshot = permit.to_snapshot()?;

    let res = crate::window_transaction_adapter::execute_single_window_ax(
        &[snapshot],
        false,
        crate::window_discovery::discover_windows,
        move |pid| {
            (
                expected_identity.clone().filter(|id| id.pid == pid),
                crate::window_peer::process_start_time(pid).ok(),
            )
        },
        macos::set_window_bounds,
    );

    map_single_window_ax_result(res)
}

pub fn execute_permitted_single_window_roundtrip_with_ops<D, Discover, ProcessCheck, SetBounds>(
    permit: SingleWindowAxPermit,
    discover: Discover,
    check_process: ProcessCheck,
    set_bounds: SetBounds,
) -> Result<PermittedSingleWindowReport, PermittedSingleWindowError>
where
    D: std::fmt::Display + std::fmt::Debug,
    Discover: FnMut() -> Result<Vec<DiscoveredWindow>, D>,
    ProcessCheck: FnMut(u32) -> (Option<crate::window_peer::PeerIdentity>, Option<crate::window_peer::ProcessStartTime>),
    SetBounds: FnMut(u32, &DiscoveredWindow, &WindowBounds) -> Result<(), AccessibilityError>,
{
    permit.consume_once()?;
    let snapshot = permit.to_snapshot()?;

    let res = crate::window_transaction_adapter::execute_single_window_ax(
        &[snapshot],
        true,
        discover,
        check_process,
        set_bounds,
    );

    map_single_window_ax_result(res)
}

#[derive(Debug, Clone, PartialEq)]
pub enum DualWindowPermitError {
    AlreadyConsumed,
    Expired,
    ClockRegression,
    InvalidTtl,
    PlanIntegrity(crate::window_transaction_adapter::DualWindowPlanIntegrityError),
    Identity(crate::window_transaction_adapter::DualWindowIdentityError),
    PlanMismatch,
    UnauthorizedWindow { window_id: u32 },
    TargetGeometryMismatch {
        expected: WindowBounds,
        requested: WindowBounds,
    },
}

/// One-shot dual-window capability credential (B6-3).
///
/// - Does NOT implement `Clone` or `Copy`.
/// - Binds both Fabric & NeoForge full identities, original/target bounds, and plan seal.
/// - Validation-only in B-6/B-7: NEVER calls any macOS AX API.
pub struct DualWindowAxPermit {
    fabric_identity: crate::window_transaction_adapter::VerifiedWindowIdentity,
    neoforge_identity: crate::window_transaction_adapter::VerifiedWindowIdentity,
    original_frames: crate::window_transaction_adapter::DualWindowFrames,
    target_frames: crate::window_transaction_adapter::DualWindowFrames,
    plan_seal: crate::window_transaction_adapter::DualWindowPlanSeal,
    validator: crate::window_transaction_adapter::DualWindowIdentityValidator,
    issued_at: std::time::Instant,
    expires_at: std::time::Instant,
    consumed: std::sync::atomic::AtomicBool,
}

impl DualWindowAxPermit {
    pub fn fabric_window_id(&self) -> u32 {
        self.fabric_identity.window_id
    }

    pub fn fabric_pid(&self) -> u32 {
        self.fabric_identity.pid
    }

    pub fn neoforge_window_id(&self) -> u32 {
        self.neoforge_identity.window_id
    }

    pub fn neoforge_pid(&self) -> u32 {
        self.neoforge_identity.pid
    }

    pub fn is_consumed(&self) -> bool {
        self.consumed.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn issue(
        plan: &crate::window_transaction_adapter::DualWindowTransactionPlan,
        current_displays: &[crate::display_geometry::DisplayGeometry],
        current_windows: &[DiscoveredWindow],
        mut check_process: impl FnMut(u32) -> (
            Option<crate::window_peer::PeerIdentity>,
            Option<crate::window_peer::ProcessStartTime>,
        ),
        ttl: std::time::Duration,
        now: std::time::Instant,
    ) -> Result<Self, DualWindowPermitError> {
        if ttl.is_zero() {
            return Err(DualWindowPermitError::InvalidTtl);
        }
        let expires_at = now.checked_add(ttl).ok_or(DualWindowPermitError::InvalidTtl)?;

        crate::window_transaction_adapter::validate_dual_window_plan_integrity(
            plan,
            current_displays,
            current_windows,
            &mut check_process,
        )
        .map_err(DualWindowPermitError::PlanIntegrity)?;

        let validator = crate::window_transaction_adapter::DualWindowIdentityValidator::from_plan(plan);
        validator
            .validate_checkpoint(
                crate::window_transaction_adapter::DualWindowIdentityCheckpoint::PrePermit,
                current_windows,
                current_displays,
                &mut check_process,
            )
            .map_err(DualWindowPermitError::Identity)?;

        Ok(Self {
            fabric_identity: plan.fabric_identity.clone(),
            neoforge_identity: plan.neoforge_identity.clone(),
            original_frames: plan.original_frames.clone(),
            target_frames: plan.target_frames.clone(),
            plan_seal: plan.seal().clone(),
            validator,
            issued_at: now,
            expires_at,
            consumed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub fn validate_scope_and_consume(
        &self,
        plan: &crate::window_transaction_adapter::DualWindowTransactionPlan,
        requested_window_id: u32,
        requested_target: &WindowBounds,
        current_displays: &[crate::display_geometry::DisplayGeometry],
        current_windows: &[DiscoveredWindow],
        mut check_process: impl FnMut(u32) -> (
            Option<crate::window_peer::PeerIdentity>,
            Option<crate::window_peer::ProcessStartTime>,
        ),
        now: std::time::Instant,
    ) -> Result<(), DualWindowPermitError> {
        if self.consumed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(DualWindowPermitError::AlreadyConsumed);
        }
        if now < self.issued_at {
            return Err(DualWindowPermitError::ClockRegression);
        }
        if now >= self.expires_at {
            return Err(DualWindowPermitError::Expired);
        }
        if plan.seal() != &self.plan_seal {
            return Err(DualWindowPermitError::PlanMismatch);
        }

        crate::window_transaction_adapter::validate_dual_window_plan_integrity(
            plan,
            current_displays,
            current_windows,
            &mut check_process,
        )
        .map_err(DualWindowPermitError::PlanIntegrity)?;

        let expected_target = if requested_window_id == self.fabric_identity.window_id {
            &self.target_frames.fabric
        } else if requested_window_id == self.neoforge_identity.window_id {
            &self.target_frames.neoforge
        } else {
            return Err(DualWindowPermitError::UnauthorizedWindow {
                window_id: requested_window_id,
            });
        };

        let within_target = valid_window_bounds(requested_target)
            && (requested_target.x - expected_target.x).abs() <= 2.0
            && (requested_target.y - expected_target.y).abs() <= 2.0
            && (requested_target.width - expected_target.width).abs() <= 2.0
            && (requested_target.height - expected_target.height).abs() <= 2.0;
        if !within_target {
            return Err(DualWindowPermitError::TargetGeometryMismatch {
                expected: expected_target.clone(),
                requested: requested_target.clone(),
            });
        }

        self.validator
            .validate_checkpoint(
                crate::window_transaction_adapter::DualWindowIdentityCheckpoint::PrePermit,
                current_windows,
                current_displays,
                &mut check_process,
            )
            .map_err(DualWindowPermitError::Identity)?;

        if self
            .consumed
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return Err(DualWindowPermitError::AlreadyConsumed);
        }

        Ok(())
    }

    pub fn original_frames(&self) -> &crate::window_transaction_adapter::DualWindowFrames {
        &self.original_frames
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DualWindowAxExecutorError {
    ExecutorDisabled,
    MutationGateDisabled,
}

/// Fail-closed dual-window AX executor design (B6-4).
/// Always disabled in B-6: `execute()` unconditionally refuses real AX execution.
pub struct DualWindowAxExecutor {
    enabled: bool,
}

impl Default for DualWindowAxExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl DualWindowAxExecutor {
    pub fn new() -> Self {
        Self { enabled: false }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

impl crate::window_transaction_adapter::DualWindowTransactionExecutor for DualWindowAxExecutor {
    type Error = DualWindowAxExecutorError;

    fn execute(
        &mut self,
        _plan: &crate::window_transaction_adapter::DualWindowTransactionPlan,
    ) -> Result<crate::window_transaction_adapter::DualWindowTransactionReport, Self::Error> {
        if let Err(AccessibilityError::WindowMutationDisabled) = ensure_window_mutation_enabled() {
            return Err(DualWindowAxExecutorError::MutationGateDisabled);
        }
        Err(DualWindowAxExecutorError::ExecutorDisabled)
    }
}

pub fn inspect_application_windows(
    pid: u32,
) -> Result<Vec<AccessibilityWindow>, AccessibilityError> {
    #[cfg(target_os = "macos")]
    {
        macos::inspect(pid)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        Err(AccessibilityError::UnsupportedPlatform)
    }
}

pub fn inspect_application_windows_for_titles_until(
    pid: u32,
    expected_titles: &[String],
    deadline: Option<std::time::Instant>,
) -> Result<Vec<AccessibilityWindow>, AccessibilityError> {
    #[cfg(target_os = "macos")]
    {
        let titles: std::collections::HashSet<String> = expected_titles.iter().cloned().collect();

        if titles.is_empty() {
            return Err(AccessibilityError::WindowIdentityUnavailable);
        }

        macos::inspect_with_titles(pid, Some(&titles), deadline)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pid, expected_titles, deadline);
        Err(AccessibilityError::UnsupportedPlatform)
    }
}

#[allow(dead_code)]
fn run_ax_then_always_verify_cg(
    ax_restore: impl FnOnce() -> Result<(), RollbackError>,
    cg_verify: impl FnOnce() -> Result<(), RollbackError>,
) -> Result<(), RollbackError> {
    let ax_result = ax_restore();
    let cg_result = cg_verify();

    combine_rollback_results(ax_result, cg_result)
}

#[allow(dead_code)]
fn combine_rollback_results(
    ax_result: Result<(), RollbackError>,
    cg_result: Result<(), RollbackError>,
) -> Result<(), RollbackError> {
    match (ax_result, cg_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(ax_error), Ok(())) => Err(ax_error),
        (Ok(()), Err(cg_error)) => Err(cg_error),
        (Err(ax_error), Err(cg_error)) => Err(RollbackError::new(
            "verifying rollback recovery",
            format!(
                "AX restoration failed: {}; CoreGraphics final verification failed: {}",
                ax_error, cg_error
            ),
        )),
    }
}

#[cfg(test)]
mod matching_tests {
    use super::*;
    use crate::window_discovery::WindowBounds;

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> WindowBounds {
        WindowBounds {
            x,
            y,
            width,
            height,
        }
    }

    fn discovered() -> DiscoveredWindow {
        DiscoveredWindow {
            window_id: 123,
            pid: 456,
            owner_name: Some("Minecraft".to_owned()),
            title: Some("Minecraft 1.21.4".to_owned()),
            bounds: bounds(100.0, 80.0, 1280.0, 720.0),
        }
    }

    fn candidate(index: usize, title: &str, geometry: WindowBounds) -> AccessibilityWindow {
        AccessibilityWindow {
            index,
            title: Some(title.to_owned()),
            bounds: Some(geometry),
        }
    }

    #[test]
    fn transaction_success_runs_all_steps_in_order() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_window_transaction(
            || {
                events.borrow_mut().push("position");
                Ok(())
            },
            || {
                events.borrow_mut().push("size");
                Ok(())
            },
            || {
                events.borrow_mut().push("verify");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(result, Ok(()));
        assert_eq!(*events.borrow(), vec!["position", "size", "verify"]);
    }

    #[test]
    fn transaction_position_failure_triggers_rollback() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let expected_error = AccessibilityError::AxCall {
            operation: "test position",
            code: -1,
        };

        let result = run_window_transaction(
            || {
                events.borrow_mut().push("position");
                Err(expected_error.clone())
            },
            || {
                events.borrow_mut().push("size");
                Ok(())
            },
            || {
                events.borrow_mut().push("verify");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(result, Err(expected_error));
        assert_eq!(*events.borrow(), vec!["position", "rollback"]);
    }

    #[test]
    fn transaction_size_failure_triggers_rollback() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let expected_error = AccessibilityError::AxCall {
            operation: "test size",
            code: -2,
        };

        let result = run_window_transaction(
            || {
                events.borrow_mut().push("position");
                Ok(())
            },
            || {
                events.borrow_mut().push("size");
                Err(expected_error.clone())
            },
            || {
                events.borrow_mut().push("verify");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(result, Err(expected_error));
        assert_eq!(*events.borrow(), vec!["position", "size", "rollback"]);
    }

    #[test]
    fn transaction_verification_failure_triggers_rollback() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let expected_error = AccessibilityError::VerificationFailed;

        let result = run_window_transaction(
            || {
                events.borrow_mut().push("position");
                Ok(())
            },
            || {
                events.borrow_mut().push("size");
                Ok(())
            },
            || {
                events.borrow_mut().push("verify");
                Err(expected_error.clone())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(result, Err(expected_error));
        assert_eq!(
            *events.borrow(),
            vec!["position", "size", "verify", "rollback"]
        );
    }

    #[test]
    fn transaction_rollback_failure_preserves_operation_error() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_window_transaction(
            || {
                events.borrow_mut().push("position");
                Ok(())
            },
            || {
                events.borrow_mut().push("size");
                Err(AccessibilityError::VerificationFailed)
            },
            || {
                events.borrow_mut().push("verify");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Err(RollbackError::new("test rollback", "test rollback failure"))
            },
        );

        assert_eq!(
            result,
            Err(AccessibilityError::RollbackFailed {
                operation: Box::new(AccessibilityError::VerificationFailed),
                rollback: RollbackError::new("test rollback", "test rollback failure"),
            })
        );
        assert_eq!(*events.borrow(), vec!["position", "size", "rollback"]);
    }

    #[test]
    fn guarded_forward_transaction_checks_identity_before_each_write() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_guarded_window_transaction(
            |stage| {
                events.borrow_mut().push(stage);
                Ok(())
            },
            || {
                events.borrow_mut().push("set_position");
                Ok(())
            },
            || {
                events.borrow_mut().push("set_size");
                Ok(())
            },
            || {
                events.borrow_mut().push("verify_geometry");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(result, Ok(()));
        assert_eq!(
            *events.borrow(),
            vec![
                "before AXPosition",
                "set_position",
                "before AXSize",
                "set_size",
                "verify_geometry",
            ]
        );
    }

    #[test]
    fn guarded_forward_transaction_stops_all_writes_when_initial_identity_fails() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_guarded_window_transaction(
            |stage| {
                events.borrow_mut().push(stage);
                Err(AccessibilityError::WindowNotFound)
            },
            || {
                events.borrow_mut().push("set_position");
                Ok(())
            },
            || {
                events.borrow_mut().push("set_size");
                Ok(())
            },
            || {
                events.borrow_mut().push("verify_geometry");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(result, Err(AccessibilityError::WindowNotFound));
        assert_eq!(*events.borrow(), vec!["before AXPosition"]);
    }

    #[test]
    fn guarded_forward_transaction_stops_second_write_when_identity_changes() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let mut checks = 0;

        let result = run_guarded_window_transaction(
            |stage| {
                events.borrow_mut().push(stage);
                checks += 1;

                if checks == 2 {
                    Err(AccessibilityError::WindowIdentityChanged("title"))
                } else {
                    Ok(())
                }
            },
            || {
                events.borrow_mut().push("set_position");
                Ok(())
            },
            || {
                events.borrow_mut().push("set_size");
                Ok(())
            },
            || {
                events.borrow_mut().push("verify_geometry");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(
            result,
            Err(AccessibilityError::WindowIdentityChanged("title"))
        );
        assert_eq!(
            *events.borrow(),
            vec![
                "before AXPosition",
                "set_position",
                "before AXSize",
                "rollback",
            ]
        );
    }

    #[test]
    fn guarded_forward_transaction_rolls_back_after_first_setter_failure() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let expected_error = AccessibilityError::AxCall {
            operation: "test position",
            code: -10,
        };

        let result = run_guarded_window_transaction(
            |stage| {
                events.borrow_mut().push(stage);
                Ok(())
            },
            || {
                events.borrow_mut().push("set_position");
                Err(expected_error.clone())
            },
            || {
                events.borrow_mut().push("set_size");
                Ok(())
            },
            || {
                events.borrow_mut().push("verify_geometry");
                Ok(())
            },
            || {
                events.borrow_mut().push("rollback");
                Ok(())
            },
        );

        assert_eq!(result, Err(expected_error));
        assert_eq!(
            *events.borrow(),
            vec!["before AXPosition", "set_position", "rollback"]
        );
    }

    #[test]
    fn guarded_rollback_runs_both_writes_when_identity_is_stable() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_guarded_rollback_setters(
            |stage| {
                events.borrow_mut().push(stage);
                Ok(())
            },
            || {
                events.borrow_mut().push("set_size");
                Ok(())
            },
            || {
                events.borrow_mut().push("set_position");
                Ok(())
            },
        );

        assert_eq!(result, Ok(()));
        assert_eq!(
            *events.borrow(),
            vec![
                "before AXSize rollback",
                "set_size",
                "before AXPosition rollback",
                "set_position",
            ]
        );
    }

    #[test]
    fn guarded_rollback_continues_after_first_setter_failure() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());
        let setter_error = AccessibilityError::VerificationFailed;

        let result = run_guarded_rollback_setters(
            |stage| {
                events.borrow_mut().push(stage);
                Ok(())
            },
            || {
                events.borrow_mut().push("set_size");
                Err(setter_error.clone())
            },
            || {
                events.borrow_mut().push("set_position");
                Ok(())
            },
        );

        let error = result.expect_err("first setter failure must be reported");
        assert!(error.detail.contains("AXSize=attempted"));
        assert!(error.detail.contains("AXPosition=attempted"));
        assert!(error.detail.contains("AXSize setter failed"));

        assert_eq!(
            *events.borrow(),
            vec![
                "before AXSize rollback",
                "set_size",
                "before AXPosition rollback",
                "set_position",
            ]
        );
    }

    #[test]
    fn guarded_rollback_stops_second_write_when_identity_changes() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_guarded_rollback_setters(
            |stage| {
                events.borrow_mut().push(stage);
                if stage == "before AXPosition rollback" {
                    return Err(RollbackError::new(
                        stage,
                        "simulated target identity change",
                    ));
                }
                Ok(())
            },
            || {
                events.borrow_mut().push("set_size");
                Ok(())
            },
            || {
                events.borrow_mut().push("set_position");
                Ok(())
            },
        );

        let error = result.expect_err("identity change must stop later writes");
        assert!(error.detail.contains("AXSize=attempted"));
        assert!(error.detail.contains("AXPosition=not_attempted"));
        assert!(error.detail.contains("simulated target identity change"));

        assert_eq!(
            *events.borrow(),
            vec![
                "before AXSize rollback",
                "set_size",
                "before AXPosition rollback",
            ]
        );
    }

    #[test]
    fn guarded_rollback_performs_no_writes_when_initial_identity_check_fails() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_guarded_rollback_setters(
            |stage| {
                events.borrow_mut().push(stage);
                Err(RollbackError::new(
                    stage,
                    "simulated initial identity failure",
                ))
            },
            || {
                events.borrow_mut().push("set_size");
                Ok(())
            },
            || {
                events.borrow_mut().push("set_position");
                Ok(())
            },
        );

        let error = result.expect_err("initial identity failure must block writes");
        assert!(error.detail.contains("AXSize=not_attempted"));
        assert!(error.detail.contains("AXPosition=not_attempted"));

        assert_eq!(*events.borrow(), vec!["before AXSize rollback"]);
    }

    #[test]
    fn ax_preparation_failure_still_runs_cg_verification() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_ax_then_always_verify_cg(
            || {
                events.borrow_mut().push("ax_preparation");
                Err(RollbackError::new(
                    "AX preparation",
                    "simulated AXWindows retrieval failure",
                ))
            },
            || {
                events.borrow_mut().push("cg_verification");
                Ok(())
            },
        );

        let error = result.expect_err("AX preparation failure must be preserved");
        assert_eq!(error.stage, "AX preparation");
        assert!(error.detail.contains("AXWindows retrieval failure"));
        assert_eq!(*events.borrow(), vec!["ax_preparation", "cg_verification"]);
    }

    #[test]
    fn ax_restore_failure_still_runs_cg_verification() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_ax_then_always_verify_cg(
            || {
                events.borrow_mut().push("ax_restore");
                Err(RollbackError::new(
                    "AX restore",
                    "simulated AX setter failure",
                ))
            },
            || {
                events.borrow_mut().push("cg_verification");
                Ok(())
            },
        );

        let error = result.expect_err("AX restore failure must be preserved");
        assert_eq!(error.stage, "AX restore");
        assert!(error.detail.contains("AX setter failure"));
        assert_eq!(*events.borrow(), vec!["ax_restore", "cg_verification"]);
    }

    #[test]
    fn ax_and_cg_failures_are_both_preserved_and_cg_runs() {
        use std::cell::RefCell;

        let events = RefCell::new(Vec::new());

        let result = run_ax_then_always_verify_cg(
            || {
                events.borrow_mut().push("ax_restore");
                Err(RollbackError::new("AX restore", "simulated AX failure"))
            },
            || {
                events.borrow_mut().push("cg_verification");
                Err(RollbackError::new(
                    "CG verification",
                    "simulated final snapshot failure",
                ))
            },
        );

        let error = result.expect_err("both failures must be reported");
        assert_eq!(error.stage, "verifying rollback recovery");
        assert!(error.detail.contains("simulated AX failure"));
        assert!(error.detail.contains("simulated final snapshot failure"));
        assert_eq!(*events.borrow(), vec!["ax_restore", "cg_verification"]);
    }

    #[test]
    fn rollback_result_combiner_accepts_two_successes() {
        assert_eq!(combine_rollback_results(Ok(()), Ok(())), Ok(()));
    }

    #[test]
    fn rollback_result_combiner_preserves_ax_failure() {
        let ax_error = RollbackError::new("AX restore", "simulated AX failure");

        let result = combine_rollback_results(Err(ax_error.clone()), Ok(()));

        assert_eq!(result, Err(ax_error));
    }

    #[test]
    fn rollback_result_combiner_preserves_cg_failure() {
        let cg_error = RollbackError::new("CG verification", "simulated CG failure");

        let result = combine_rollback_results(Ok(()), Err(cg_error.clone()));

        assert_eq!(result, Err(cg_error));
    }

    #[test]
    fn rollback_result_combiner_preserves_both_failures() {
        let ax_error = RollbackError::new("AX restore", "simulated AX failure");
        let cg_error = RollbackError::new("CG verification", "simulated CG failure");

        let result = combine_rollback_results(Err(ax_error), Err(cg_error));

        let error = result.expect_err("both failures must be reported");

        assert_eq!(error.stage, "verifying rollback recovery");
        assert!(error.detail.contains("AX restoration failed"));
        assert!(error.detail.contains("simulated AX failure"));
        assert!(
            error
                .detail
                .contains("CoreGraphics final verification failed")
        );
        assert!(error.detail.contains("simulated CG failure"));
    }

    #[test]
    fn fresh_identity_accepts_unchanged_window() {
        let target = discovered();
        assert_eq!(
            verify_fresh_window_identity(&target, &[target.clone()]),
            Ok(())
        );
    }

    #[test]
    fn fresh_identity_rejects_missing_window() {
        assert_eq!(
            verify_fresh_window_identity(&discovered(), &[]),
            Err(AccessibilityError::WindowNotFound)
        );
    }

    #[test]
    fn fresh_identity_rejects_duplicate_window_id() {
        let target = discovered();
        assert_eq!(
            verify_fresh_window_identity(&target, &[target.clone(), target.clone()]),
            Err(AccessibilityError::AmbiguousWindowMatch(2))
        );
    }

    #[test]
    fn fresh_identity_rejects_pid_change() {
        let target = discovered();
        let mut actual = target.clone();
        actual.pid += 1;

        assert_eq!(
            verify_fresh_window_identity(&target, &[actual]),
            Err(AccessibilityError::ProcessMismatch {
                expected: target.pid,
                actual: target.pid + 1,
            })
        );
    }

    #[test]
    fn fresh_identity_rejects_owner_change() {
        let target = discovered();
        let mut actual = target.clone();
        actual.owner_name = Some("Different Application".to_owned());

        assert_eq!(
            verify_fresh_window_identity(&target, &[actual]),
            Err(AccessibilityError::WindowIdentityChanged("owner"))
        );
    }

    #[test]
    fn fresh_identity_rejects_title_change() {
        let target = discovered();
        let mut actual = target.clone();
        actual.title = Some("Different Window".to_owned());

        assert_eq!(
            verify_fresh_window_identity(&target, &[actual]),
            Err(AccessibilityError::WindowIdentityChanged("title"))
        );
    }

    #[test]
    fn fresh_identity_rejects_geometry_change() {
        let target = discovered();
        let mut actual = target.clone();
        actual.bounds.x += 3.0;

        assert_eq!(
            verify_fresh_window_identity(&target, &[actual]),
            Err(AccessibilityError::WindowIdentityChanged("geometry"))
        );
    }

    #[test]
    fn fresh_identity_accepts_geometry_within_two_points() {
        let target = discovered();
        let mut actual = target.clone();
        actual.bounds.x += 2.0;
        actual.bounds.width -= 1.5;

        assert_eq!(verify_fresh_window_identity(&target, &[actual]), Ok(()));
    }

    #[test]
    fn identity_only_accepts_intermediate_geometry() {
        let target = discovered();
        let mut actual = target.clone();
        actual.bounds.x += 40.0;
        actual.bounds.width -= 80.0;

        assert_eq!(
            verify_fresh_window_identity_only(&target, &[actual]),
            Ok(())
        );
    }

    #[test]
    fn identity_only_rejects_pid_change() {
        let target = discovered();
        let mut actual = target.clone();
        actual.pid += 1;

        assert_eq!(
            verify_fresh_window_identity_only(&target, &[actual]),
            Err(AccessibilityError::ProcessMismatch {
                expected: target.pid,
                actual: target.pid + 1,
            })
        );
    }

    #[test]
    fn identity_only_rejects_missing_owner_even_when_both_are_none() {
        let mut expected = discovered();
        expected.owner_name = None;

        let mut actual = expected.clone();
        actual.owner_name = None;

        assert_eq!(
            verify_fresh_window_identity_only(&expected, &[actual]),
            Err(AccessibilityError::WindowIdentityUnavailable)
        );
    }

    #[test]
    fn identity_only_rejects_missing_title_even_when_both_are_none() {
        let mut expected = discovered();
        expected.title = None;

        let mut actual = expected.clone();
        actual.title = None;

        assert_eq!(
            verify_fresh_window_identity_only(&expected, &[actual]),
            Err(AccessibilityError::WindowIdentityUnavailable)
        );
    }

    #[test]
    fn identity_only_rejects_empty_owner_name() {
        let mut expected = discovered();
        expected.owner_name = Some(String::new());

        let actual = expected.clone();

        assert_eq!(
            verify_fresh_window_identity_only(&expected, &[actual]),
            Err(AccessibilityError::WindowIdentityUnavailable)
        );
    }

    #[test]
    fn identity_only_rejects_empty_title() {
        let mut expected = discovered();
        expected.title = Some(String::new());

        let actual = expected.clone();

        assert_eq!(
            verify_fresh_window_identity_only(&expected, &[actual]),
            Err(AccessibilityError::WindowIdentityUnavailable)
        );
    }

    #[test]
    fn rollback_geometry_accepts_exact_match() {
        let expected = bounds(100.0, 80.0, 1280.0, 720.0);
        assert!(geometry_matches(&expected, &expected));
    }

    #[test]
    fn rollback_geometry_accepts_one_point_difference() {
        let expected = bounds(100.0, 80.0, 1280.0, 720.0);
        let actual = bounds(101.0, 79.0, 1281.0, 719.0);
        assert!(geometry_matches(&actual, &expected));
    }

    #[test]
    fn rollback_geometry_rejects_difference_over_one_point() {
        let expected = bounds(100.0, 80.0, 1280.0, 720.0);
        let actual = bounds(101.01, 80.0, 1280.0, 720.0);
        assert!(!geometry_matches(&actual, &expected));
    }

    #[test]
    fn rollback_geometry_rejects_invalid_actual_geometry() {
        let expected = bounds(100.0, 80.0, 1280.0, 720.0);
        let actual = bounds(f64::NAN, 80.0, 1280.0, 720.0);
        assert!(!geometry_matches(&actual, &expected));
    }

    #[test]
    fn rollback_geometry_rejects_invalid_expected_geometry() {
        let actual = bounds(100.0, 80.0, 1280.0, 720.0);
        let expected = bounds(100.0, 80.0, 0.0, 720.0);
        assert!(!geometry_matches(&actual, &expected));
    }

    #[test]
    fn rollback_match_accepts_unique_title_with_intermediate_geometry() {
        let candidates = vec![candidate(
            4,
            "Minecraft 1.21.4",
            bounds(0.0, 464.0, 735.0, 492.0),
        )];

        assert_eq!(
            match_accessibility_window_for_rollback(Some("Minecraft 1.21.4"), &candidates),
            Ok(4)
        );
    }

    #[test]
    fn rollback_match_rejects_duplicate_titles() {
        let candidates = vec![
            candidate(0, "Minecraft 1.21.4", bounds(0.0, 0.0, 800.0, 600.0)),
            candidate(1, "Minecraft 1.21.4", bounds(10.0, 10.0, 800.0, 600.0)),
        ];

        assert_eq!(
            match_accessibility_window_for_rollback(Some("Minecraft 1.21.4"), &candidates),
            Err(AccessibilityError::AmbiguousWindowMatch(2))
        );
    }

    #[test]
    fn rollback_match_rejects_missing_or_invalid_geometry() {
        let missing_geometry = vec![AccessibilityWindow {
            index: 0,
            title: Some("Minecraft 1.21.4".to_owned()),
            bounds: None,
        }];

        assert_eq!(
            match_accessibility_window_for_rollback(Some("Minecraft 1.21.4"), &missing_geometry),
            Err(AccessibilityError::InvalidWindowBounds)
        );

        let invalid_geometry = vec![candidate(
            1,
            "Minecraft 1.21.4",
            bounds(0.0, 0.0, f64::NAN, 600.0),
        )];

        assert_eq!(
            match_accessibility_window_for_rollback(Some("Minecraft 1.21.4"), &invalid_geometry),
            Err(AccessibilityError::InvalidWindowBounds)
        );
    }

    #[test]
    fn rollback_match_rejects_missing_title() {
        let candidates = vec![candidate(
            0,
            "Minecraft 1.21.4",
            bounds(0.0, 0.0, 800.0, 600.0),
        )];

        assert_eq!(
            match_accessibility_window_for_rollback(None, &candidates),
            Err(AccessibilityError::WindowIdentityUnavailable)
        );
    }

    #[test]
    fn matches_exact_title_and_geometry() {
        let candidates = vec![candidate(
            3,
            "Minecraft 1.21.4",
            bounds(100.0, 80.0, 1280.0, 720.0),
        )];

        assert_eq!(
            match_accessibility_window(&discovered(), &candidates),
            Ok(3)
        );
    }

    #[test]
    fn accepts_small_geometry_difference() {
        let candidates = vec![candidate(
            2,
            "Minecraft 1.21.4",
            bounds(101.5, 79.0, 1281.0, 718.5),
        )];

        assert_eq!(
            match_accessibility_window(&discovered(), &candidates),
            Ok(2)
        );
    }

    #[test]
    fn rejects_different_title() {
        let candidates = vec![candidate(
            0,
            "Minecraft",
            bounds(100.0, 80.0, 1280.0, 720.0),
        )];

        assert_eq!(
            match_accessibility_window(&discovered(), &candidates),
            Err(AccessibilityError::WindowNotFound)
        );
    }

    #[test]
    fn rejects_geometry_outside_tolerance() {
        let candidates = vec![candidate(
            0,
            "Minecraft 1.21.4",
            bounds(103.0, 80.0, 1280.0, 720.0),
        )];

        assert_eq!(
            match_accessibility_window(&discovered(), &candidates),
            Err(AccessibilityError::WindowNotFound)
        );
    }

    #[test]
    fn rejects_ambiguous_matches() {
        let candidates = vec![
            candidate(0, "Minecraft 1.21.4", bounds(100.0, 80.0, 1280.0, 720.0)),
            candidate(1, "Minecraft 1.21.4", bounds(101.0, 80.0, 1280.0, 720.0)),
        ];

        assert_eq!(
            match_accessibility_window(&discovered(), &candidates),
            Err(AccessibilityError::AmbiguousWindowMatch(2))
        );
    }

    #[test]
    fn rejects_missing_title() {
        let mut target = discovered();
        target.title = None;

        assert_eq!(
            match_accessibility_window(&target, &[]),
            Err(AccessibilityError::WindowIdentityUnavailable)
        );
    }

    #[test]
    fn rejects_invalid_target_geometry() {
        let mut target = discovered();
        target.bounds.width = f64::NAN;

        assert_eq!(
            match_accessibility_window(&target, &[]),
            Err(AccessibilityError::WindowIdentityUnavailable)
        );
    }

    #[test]
    fn ignores_candidates_without_bounds() {
        let candidates = vec![
            AccessibilityWindow {
                index: 0,
                title: Some("Minecraft 1.21.4".to_owned()),
                bounds: None,
            },
            candidate(1, "Minecraft 1.21.4", bounds(100.0, 80.0, 1280.0, 720.0)),
        ];

        assert_eq!(
            match_accessibility_window(&discovered(), &candidates),
            Ok(1)
        );
    }
}

#[cfg(test)]
mod mutation_gate_tests {
    use super::*;

    #[test]
    fn window_mutation_gate_fails_closed() {
        let result = ensure_window_mutation_enabled();

        assert_eq!(result, Err(AccessibilityError::WindowMutationDisabled));
    }

    #[test]
    fn window_mutation_disabled_error_is_explicit() {
        let message = AccessibilityError::WindowMutationDisabled.to_string();

        assert!(message.contains("Window mutations are disabled"));
        assert!(message.contains("identity authorization"));
    }

    #[test]
    fn permitted_single_window_roundtrip_enforces_all_safety_boundaries() {
        use std::cell::RefCell;

        // 1 & 2. Global gate remains disabled; unpermitted setter fails closed.
        assert_eq!(
            ensure_window_mutation_enabled(),
            Err(AccessibilityError::WindowMutationDisabled)
        );
        let fabric = DiscoveredWindow {
            window_id: 25401,
            pid: 5962,
            owner_name: Some("java".to_owned()),
            title: Some("Minecraft* 1.21.4".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 464.0,
                width: 735.0,
                height: 431.0,
            },
        };
        let neoforge = DiscoveredWindow {
            window_id: 25383,
            pid: 6169,
            owner_name: Some("java".to_owned()),
            title: Some("Minecraft* 1.21.4 - NeoForge".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 33.0,
                width: 735.0,
                height: 431.0,
            },
        };
        let target = WindowBounds {
            x: 20.0,
            y: 484.0,
            width: 735.0,
            height: 431.0,
        };
        assert_eq!(
            set_application_window_bounds(5962, &fabric, &target),
            Err(AccessibilityError::WindowMutationDisabled)
        );

        let id_fabric = crate::window_peer::PeerIdentity {
            pid: 5962,
            pid_version: 11,
            audit_token: [5962, 11, 0, 0, 0, 0, 0, 0],
        };
        let st_fabric = crate::window_peer::ProcessStartTime {
            seconds: 1700001000,
            microseconds: 42,
        };

        // 3. Wrong window_id / pid / audit_token / start_time are all rejected.
        let p_bad_token = SingleWindowAxPermit::issue(
            &fabric,
            target.clone(),
            Some(id_fabric.clone()),
            st_fabric.clone(),
        )
        .unwrap();
        let bad_id = crate::window_peer::PeerIdentity {
            pid: 5962,
            pid_version: 12,
            audit_token: [5962, 12, 0, 0, 0, 0, 0, 0],
        };
        let err_token = execute_permitted_single_window_roundtrip_with_ops(
            p_bad_token,
            || Ok::<_, &'static str>(vec![fabric.clone(), neoforge.clone()]),
            |_| (Some(bad_id.clone()), Some(st_fabric.clone())),
            |_, _, _| Ok(()),
        )
        .unwrap_err();
        assert!(matches!(err_token, PermittedSingleWindowError::Snapshot(_)));

        let p_bad_st = SingleWindowAxPermit::issue(
            &fabric,
            target.clone(),
            Some(id_fabric.clone()),
            st_fabric.clone(),
        )
        .unwrap();
        let err_st = execute_permitted_single_window_roundtrip_with_ops(
            p_bad_st,
            || Ok::<_, &'static str>(vec![fabric.clone(), neoforge.clone()]),
            |_| {
                (
                    Some(id_fabric.clone()),
                    Some(crate::window_peer::ProcessStartTime {
                        seconds: 1700009999,
                        microseconds: 42,
                    }),
                )
            },
            |_, _, _| Ok(()),
        )
        .unwrap_err();
        assert!(matches!(err_st, PermittedSingleWindowError::Snapshot(_)));

        // 4. Permit is strictly one-shot (consume_once rejects any second consumption).
        let p_once = SingleWindowAxPermit::issue(
            &fabric,
            target.clone(),
            Some(id_fabric.clone()),
            st_fabric.clone(),
        )
        .unwrap();
        assert!(p_once.consume_once().is_ok());
        assert_eq!(
            execute_permitted_single_window_roundtrip_with_ops(
                p_once,
                || Ok::<_, &'static str>(vec![fabric.clone()]),
                |_| (Some(id_fabric.clone()), Some(st_fabric.clone())),
                |_, _, _| Ok(()),
            ),
            Err(PermittedSingleWindowError::PermitAlreadyConsumed)
        );

        // 5, 6, 7, 9. Valid roundtrip moves Fabric once, verifies target, restores original,
        // verifies original, and leaves NeoForge completely untouched.
        let state = RefCell::new(vec![fabric.clone(), neoforge.clone()]);
        let setter_calls = RefCell::new(Vec::<(u32, u32, f64, f64)>::new());
        let p_valid = SingleWindowAxPermit::issue(
            &fabric,
            target.clone(),
            Some(id_fabric.clone()),
            st_fabric.clone(),
        )
        .unwrap();

        let report = execute_permitted_single_window_roundtrip_with_ops(
            p_valid,
            || Ok::<_, &'static str>(state.borrow().clone()),
            |_| (Some(id_fabric.clone()), Some(st_fabric.clone())),
            |pid, win, new_bounds| {
                setter_calls
                    .borrow_mut()
                    .push((pid, win.window_id, new_bounds.x, new_bounds.y));
                let mut guard = state.borrow_mut();
                let entry = guard
                    .iter_mut()
                    .find(|w| w.window_id == win.window_id && w.pid == pid)
                    .ok_or(AccessibilityError::WindowNotFound)?;
                entry.bounds = new_bounds.clone();
                Ok(())
            },
        )
        .expect("permitted single-window roundtrip must succeed");

        assert!(!report.transaction_ready);
        assert!(report.applied);
        assert!(report.post_apply_verified);
        assert!(report.rolled_back);
        assert!(report.post_rollback_verified);
        assert_eq!(report.final_bounds, fabric.bounds);
        assert_eq!(
            *setter_calls.borrow(),
            vec![(5962, 25401, 20.0, 484.0), (5962, 25401, 0.0, 464.0)]
        );
        assert_eq!(state.borrow()[0].bounds, fabric.bounds);
        assert_eq!(state.borrow()[1].bounds, neoforge.bounds);

        // 8. Rollback failure cannot return success.
        let rb_state = RefCell::new(vec![fabric.clone()]);
        let p_rb_fail = SingleWindowAxPermit::issue(
            &fabric,
            target.clone(),
            Some(id_fabric.clone()),
            st_fabric.clone(),
        )
        .unwrap();
        let rb_err = execute_permitted_single_window_roundtrip_with_ops(
            p_rb_fail,
            || Ok::<_, &'static str>(rb_state.borrow().clone()),
            |_| (Some(id_fabric.clone()), Some(st_fabric.clone())),
            |_, _, new_bounds| {
                if (new_bounds.x - 20.0).abs() < 1.0 {
                    rb_state.borrow_mut()[0].bounds = new_bounds.clone();
                    Ok(())
                } else {
                    Err(AccessibilityError::PermissionDenied)
                }
            },
        )
        .unwrap_err();
        assert!(matches!(
            rb_err,
            PermittedSingleWindowError::RollbackFailed { .. }
        ));
    }

    // --- Stage B-6: DualWindowAxPermit & Executor Isolation Tests ---

    fn b6_test_plan_and_env() -> (
        crate::window_transaction_adapter::DualWindowTransactionPlan,
        Vec<crate::display_geometry::DisplayGeometry>,
        Vec<DiscoveredWindow>,
    ) {
        use crate::display_geometry::DisplayGeometry;
        use crate::window_layout::{LayoutConstraints, LayoutDirection};
        use crate::window_peer::{PeerIdentity, ProcessStartTime};
        use crate::window_transaction_adapter::{
            DualWindowCandidate, DualWindowPreflightRequest, DualWindowRole,
            GeometryStabilityConfig, build_dual_window_read_only_preflight_with_clock,
            build_dual_window_transaction_plan,
        };

        let displays = vec![DisplayGeometry {
            display_id: 1,
            bounds: WindowBounds {
                x: 0.0,
                y: 0.0,
                width: 1470.0,
                height: 956.0,
            },
            pixel_width: 2940,
            pixel_height: 1912,
            cg_pixel_width: 2940,
            cg_pixel_height: 1912,
            scale_x: 2.0,
            scale_y: 2.0,
            is_main: true,
            is_builtin: true,
            rotation_degrees: 0.0,
        }];
        let fabric = DiscoveredWindow {
            window_id: 25401,
            pid: 5962,
            owner_name: Some("java".to_owned()),
            title: Some("Minecraft* 1.21.4 (Fabric)".to_owned()),
            bounds: WindowBounds {
                x: -1.0,
                y: 465.0,
                width: 735.0,
                height: 431.0,
            },
        };
        let neoforge = DiscoveredWindow {
            window_id: 25383,
            pid: 6169,
            owner_name: Some("java".to_owned()),
            title: Some("Minecraft* 1.21.4 (NeoForge)".to_owned()),
            bounds: WindowBounds {
                x: 0.0,
                y: 33.0,
                width: 735.0,
                height: 431.0,
            },
        };
        let req = DualWindowPreflightRequest {
            fabric: DualWindowCandidate {
                role: DualWindowRole::FabricAuthoritative,
                loader: "fabric".to_owned(),
                expected_window_id: 25401,
                expected_pid: 5962,
                expected_identity: Some(PeerIdentity {
                    pid: 5962,
                    pid_version: 42,
                    audit_token: [11, 9, 0, 0, 0, 0, 0, 0],
                }),
                expected_start_time: Some(ProcessStartTime {
                    seconds: 1_700_000_100,
                    microseconds: 0,
                }),
                expected_owner: Some("java".to_owned()),
                expected_title: Some("Minecraft* 1.21.4 (Fabric)".to_owned()),
            },
            neoforge: DualWindowCandidate {
                role: DualWindowRole::NeoForgeVisualDelegate,
                loader: "neoforge".to_owned(),
                expected_window_id: 25383,
                expected_pid: 6169,
                expected_identity: Some(PeerIdentity {
                    pid: 6169,
                    pid_version: 42,
                    audit_token: [22, 9, 0, 0, 0, 0, 0, 0],
                }),
                expected_start_time: Some(ProcessStartTime {
                    seconds: 1_700_000_200,
                    microseconds: 0,
                }),
                expected_owner: Some("java".to_owned()),
                expected_title: Some("Minecraft* 1.21.4 (NeoForge)".to_owned()),
            },
            display_id: Some(1),
            direction: LayoutDirection::Overlap,
            constraints: LayoutConstraints::default(),
            stability_config: GeometryStabilityConfig {
                required_consecutive: 2,
                sample_interval: std::time::Duration::from_millis(10),
                timeout: std::time::Duration::from_millis(100),
                tolerance: 2.0,
            },
        };
        let base = std::time::Instant::now();
        let elapsed = std::cell::Cell::new(std::time::Duration::ZERO);
        let preflight = build_dual_window_read_only_preflight_with_clock(
            &req,
            || Ok::<_, &'static str>(vec![fabric.clone(), neoforge.clone()]),
            || Ok(displays.clone()),
            b6_test_proc,
            || base + elapsed.get(),
            |d| elapsed.set(elapsed.get() + d),
        )
        .unwrap();
        let plan = build_dual_window_transaction_plan(&preflight).unwrap();
        (plan, displays, vec![fabric, neoforge])
    }

    fn b6_test_proc(
        pid: u32,
    ) -> (
        Option<crate::window_peer::PeerIdentity>,
        Option<crate::window_peer::ProcessStartTime>,
    ) {
        use crate::window_peer::{PeerIdentity, ProcessStartTime};
        match pid {
            5962 => (
                Some(PeerIdentity {
                    pid: 5962,
                    pid_version: 42,
                    audit_token: [11, 9, 0, 0, 0, 0, 0, 0],
                }),
                Some(ProcessStartTime {
                    seconds: 1_700_000_100,
                    microseconds: 0,
                }),
            ),
            6169 => (
                Some(PeerIdentity {
                    pid: 6169,
                    pid_version: 42,
                    audit_token: [22, 9, 0, 0, 0, 0, 0, 0],
                }),
                Some(ProcessStartTime {
                    seconds: 1_700_000_200,
                    microseconds: 0,
                }),
            ),
            _ => (None, None),
        }
    }

    #[test]
    fn b6_permit_issues_and_consumes_once_without_ax() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .expect("permit should issue for valid plan");
        assert_eq!(permit.original_frames(), &plan.original_frames);

        permit
            .validate_scope_and_consume(
                &plan,
                plan.fabric_identity.window_id,
                &plan.target_frames.fabric,
                &displays,
                &windows,
                b6_test_proc,
                now + std::time::Duration::from_secs(1),
            )
            .expect("first scope validation and consume should succeed");
    }

    #[test]
    fn b6_permit_rejects_double_consumption() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .unwrap();

        permit
            .validate_scope_and_consume(
                &plan,
                plan.fabric_identity.window_id,
                &plan.target_frames.fabric,
                &displays,
                &windows,
                b6_test_proc,
                now,
            )
            .unwrap();

        let err = permit
            .validate_scope_and_consume(
                &plan,
                plan.neoforge_identity.window_id,
                &plan.target_frames.neoforge,
                &displays,
                &windows,
                b6_test_proc,
                now,
            )
            .unwrap_err();
        assert_eq!(err, DualWindowPermitError::AlreadyConsumed);
    }

    #[test]
    fn b6_permit_rejects_expired_consumption() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .unwrap();

        let err = permit
            .validate_scope_and_consume(
                &plan,
                plan.fabric_identity.window_id,
                &plan.target_frames.fabric,
                &displays,
                &windows,
                b6_test_proc,
                now + std::time::Duration::from_secs(6),
            )
            .unwrap_err();
        assert_eq!(err, DualWindowPermitError::Expired);
    }

    #[test]
    fn b6_permit_rejects_consumption_after_identity_change() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .unwrap();

        let err = permit
            .validate_scope_and_consume(
                &plan,
                plan.fabric_identity.window_id,
                &plan.target_frames.fabric,
                &displays,
                &windows,
                |pid| {
                    if pid == 5962 {
                        (None, None)
                    } else {
                        b6_test_proc(pid)
                    }
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(err, DualWindowPermitError::PlanIntegrity(_)));
    }

    #[test]
    fn b6_permit_rejects_consumption_after_plan_change() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .unwrap();

        let mut modified_plan = plan.clone();
        modified_plan.target_frames.fabric.x += 10.0;
        let err = permit
            .validate_scope_and_consume(
                &modified_plan,
                plan.fabric_identity.window_id,
                &plan.target_frames.fabric,
                &displays,
                &windows,
                b6_test_proc,
                now,
            )
            .unwrap_err();
        assert_eq!(
            err,
            DualWindowPermitError::PlanIntegrity(
                crate::window_transaction_adapter::DualWindowPlanIntegrityError::PlanFieldTampered(
                    "target_frames"
                )
            )
        );
    }

    #[test]
    fn b6_permit_rejects_unauthorized_window() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .unwrap();

        let err = permit
            .validate_scope_and_consume(
                &plan,
                99999,
                &plan.target_frames.fabric,
                &displays,
                &windows,
                b6_test_proc,
                now,
            )
            .unwrap_err();
        assert_eq!(
            err,
            DualWindowPermitError::UnauthorizedWindow { window_id: 99999 }
        );
    }

    #[test]
    fn b6_permit_rejects_modified_target_geometry() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .unwrap();

        let mut modified_target = plan.target_frames.fabric.clone();
        modified_target.x += 50.0;
        let err = permit
            .validate_scope_and_consume(
                &plan,
                plan.fabric_identity.window_id,
                &modified_target,
                &displays,
                &windows,
                b6_test_proc,
                now,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            DualWindowPermitError::TargetGeometryMismatch { .. }
        ));
    }

    #[test]
    fn b6_ax_executor_is_disabled_by_default_and_fails_closed() {
        use crate::window_transaction_adapter::DualWindowTransactionExecutor;
        let (plan, _, _) = b6_test_plan_and_env();
        let mut executor = DualWindowAxExecutor::new();
        assert!(!executor.is_enabled());
        assert_eq!(
            executor.execute(&plan),
            Err(DualWindowAxExecutorError::MutationGateDisabled)
        );
    }

    #[test]
    fn b6_cli_has_no_dual_window_ax_enable_flag_and_gate_stays_disabled() {
        assert_eq!(
            ensure_window_mutation_enabled(),
            Err(AccessibilityError::WindowMutationDisabled)
        );
        let main_src = include_str!("main.rs");
        assert!(!main_src.contains("DualWindowAxExecutor"));
        assert!(!main_src.contains("DualWindowAxPermit"));
    }

    // --- Stage B-7: Adversarial Concurrency, Clock & Boundary Tests ---

    #[test]
    fn b7_permit_concurrent_consumption_allows_exactly_one_winner() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(10),
            now,
        )
        .unwrap();

        let thread_count = 8usize;
        let barrier = std::sync::Barrier::new(thread_count);
        let results: Vec<Result<(), DualWindowPermitError>> = std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(thread_count);
            for _ in 0..thread_count {
                handles.push(s.spawn(|| {
                    barrier.wait();
                    permit.validate_scope_and_consume(
                        &plan,
                        plan.fabric_identity.window_id,
                        &plan.target_frames.fabric,
                        &displays,
                        &windows,
                        b6_test_proc,
                        now,
                    )
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        let ok_count = results.iter().filter(|r| r.is_ok()).count();
        let already_consumed_count = results
            .iter()
            .filter(|r| matches!(r, Err(DualWindowPermitError::AlreadyConsumed)))
            .count();
        assert_eq!(ok_count, 1, "exactly one thread must win the permit");
        assert_eq!(
            already_consumed_count,
            thread_count - 1,
            "all losing threads must receive AlreadyConsumed"
        );
    }

    #[test]
    fn b7_permit_exact_ttl_boundary_expires_at_deadline() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let ttl = std::time::Duration::from_millis(500);

        let permit_at_deadline = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            ttl,
            now,
        )
        .unwrap();
        assert_eq!(
            permit_at_deadline.validate_scope_and_consume(
                &plan,
                plan.fabric_identity.window_id,
                &plan.target_frames.fabric,
                &displays,
                &windows,
                b6_test_proc,
                now + ttl,
            ),
            Err(DualWindowPermitError::Expired)
        );

        let permit_before_deadline = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            ttl,
            now,
        )
        .unwrap();
        assert!(
            permit_before_deadline
                .validate_scope_and_consume(
                    &plan,
                    plan.fabric_identity.window_id,
                    &plan.target_frames.fabric,
                    &displays,
                    &windows,
                    b6_test_proc,
                    now + ttl - std::time::Duration::from_nanos(1),
                )
                .is_ok()
        );
    }

    #[test]
    fn b7_permit_rejects_clock_regression_fail_closed() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let issued_at = std::time::Instant::now();
        let regressed = issued_at
            .checked_sub(std::time::Duration::from_secs(10))
            .unwrap_or(issued_at);
        // Only run regression assertion if platform Instant supports subtracting 10s.
        if regressed < issued_at {
            let permit = DualWindowAxPermit::issue(
                &plan,
                &displays,
                &windows,
                b6_test_proc,
                std::time::Duration::from_secs(5),
                issued_at,
            )
            .unwrap();
            assert_eq!(
                permit.validate_scope_and_consume(
                    &plan,
                    plan.fabric_identity.window_id,
                    &plan.target_frames.fabric,
                    &displays,
                    &windows,
                    b6_test_proc,
                    regressed,
                ),
                Err(DualWindowPermitError::ClockRegression)
            );
        }
    }

    #[test]
    fn b7_permit_rejects_ttl_overflow_and_zero_ttl() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();

        let err_zero = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::ZERO,
            now,
        );
        assert!(matches!(err_zero, Err(DualWindowPermitError::InvalidTtl)));

        let err_overflow = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::MAX,
            now,
        );
        assert!(matches!(err_overflow, Err(DualWindowPermitError::InvalidTtl)));
    }

    #[test]
    fn b7_permit_rejects_nan_target_bounds() {
        let (plan, displays, windows) = b6_test_plan_and_env();
        let now = std::time::Instant::now();
        let permit = DualWindowAxPermit::issue(
            &plan,
            &displays,
            &windows,
            b6_test_proc,
            std::time::Duration::from_secs(5),
            now,
        )
        .unwrap();

        let mut nan_target = plan.target_frames.fabric.clone();
        nan_target.x = f64::NAN;
        let err = permit
            .validate_scope_and_consume(
                &plan,
                plan.fabric_identity.window_id,
                &nan_target,
                &displays,
                &windows,
                b6_test_proc,
                now,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            DualWindowPermitError::TargetGeometryMismatch { .. }
        ));
    }

    #[test]
    fn b7_macos_ax_module_is_private_and_no_unpermitted_public_ax_setter() {
        let src = include_str!("window_accessibility.rs");
        let prod = src
            .split("#[cfg(test)]\nmod mutation_gate_tests")
            .next()
            .expect("prod section");
        assert!(prod.contains("\nmod macos {"));
        assert!(!prod.contains("pub mod macos"));
        assert!(!prod.contains("pub(crate) mod macos"));
    }
}

use crate::display_geometry::DisplayGeometry;
use crate::window_discovery::{DiscoveredWindow, WindowBounds};
use crate::window_orchestrator::lifecycle::{LoaderKind, OrchestratorWindowCandidate};
use crate::window_peer::{PeerIdentity, ProcessStartTime};

pub fn default_displays() -> Vec<DisplayGeometry> {
    vec![DisplayGeometry {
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
    }]
}

pub fn default_candidates() -> Vec<OrchestratorWindowCandidate> {
    vec![
        OrchestratorWindowCandidate {
            loader: LoaderKind::Fabric,
            window_id: 25401,
            pid: 5962,
            expected_identity: Some(PeerIdentity {
                pid: 5962,
                pid_version: 10,
                audit_token: [11, 9, 0, 0, 0, 0, 0, 0],
            }),
            expected_start_time: Some(ProcessStartTime {
                seconds: 1_700_000_100,
                microseconds: 0,
            }),
            expected_owner: Some("java".to_owned()),
            expected_title: Some("Minecraft* 1.21.4 (Fabric)".to_owned()),
        },
        OrchestratorWindowCandidate {
            loader: LoaderKind::NeoForge,
            window_id: 25383,
            pid: 6169,
            expected_identity: Some(PeerIdentity {
                pid: 6169,
                pid_version: 20,
                audit_token: [22, 9, 0, 0, 0, 0, 0, 0],
            }),
            expected_start_time: Some(ProcessStartTime {
                seconds: 1_700_000_200,
                microseconds: 0,
            }),
            expected_owner: Some("java".to_owned()),
            expected_title: Some("Minecraft* 1.21.4 (NeoForge)".to_owned()),
        },
    ]
}

pub fn default_windows() -> Vec<DiscoveredWindow> {
    vec![
        DiscoveredWindow {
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
        },
        DiscoveredWindow {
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
        },
    ]
}

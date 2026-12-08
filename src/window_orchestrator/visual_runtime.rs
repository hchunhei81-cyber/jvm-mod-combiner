use std::collections::HashMap;

use crate::window_orchestrator::lifecycle::LoaderKind;

/// N-1..N-4: Frozen Identity Contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualRuntimeIdentity {
    pub session_id: String,
    pub state_version: u64,
    pub topology_epoch: u64,
    pub world_epoch: u64,
}

/// N-1 / N-2 / N-17: Real client process & window discovery record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredClientProcess {
    pub loader: LoaderKind,
    pub pid: u32,
    pub pid_version: u64,
    pub process_start_time_ns: u64,
    pub window_id: Option<u64>,
    pub identity: VisualRuntimeIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisualSessionError {
    UnknownSession,
    StaleTopologyEpoch { expected: u64, got: u64 },
    StaleWorldEpoch { expected: u64, got: u64 },
    MissingWindowBinding,
}

/// N-3: Client session lifecycle registry (fail-closed on stale epochs).
#[derive(Debug, Default)]
pub struct ClientSessionRegistry {
    active_session_id: String,
    topology_epoch: u64,
    world_epoch: u64,
    clients: HashMap<LoaderKind, DiscoveredClientProcess>,
}

impl ClientSessionRegistry {
    pub fn new(session_id: impl Into<String>, topology_epoch: u64, world_epoch: u64) -> Self {
        Self {
            active_session_id: session_id.into(),
            topology_epoch,
            world_epoch,
            clients: HashMap::new(),
        }
    }

    pub fn bind_client(
        &mut self,
        client: DiscoveredClientProcess,
    ) -> Result<(), VisualSessionError> {
        if client.identity.session_id != self.active_session_id {
            return Err(VisualSessionError::UnknownSession);
        }
        if client.identity.topology_epoch != self.topology_epoch {
            return Err(VisualSessionError::StaleTopologyEpoch {
                expected: self.topology_epoch,
                got: client.identity.topology_epoch,
            });
        }
        if client.identity.world_epoch != self.world_epoch {
            return Err(VisualSessionError::StaleWorldEpoch {
                expected: self.world_epoch,
                got: client.identity.world_epoch,
            });
        }
        self.clients.insert(client.loader, client);
        Ok(())
    }

    pub fn rotate_session(&mut self, new_session_id: impl Into<String>, new_world_epoch: u64) {
        self.active_session_id = new_session_id.into();
        self.world_epoch = new_world_epoch;
        self.clients.clear();
    }

    pub fn bump_topology_epoch(&mut self, new_topology_epoch: u64) {
        self.topology_epoch = new_topology_epoch;
        self.clients.clear();
    }

    pub fn get_client(&self, loader: LoaderKind) -> Option<&DiscoveredClientProcess> {
        self.clients.get(&loader)
    }

    pub fn active_client_count(&self) -> usize {
        self.clients.len()
    }
}

/// N-5..N-10: Frozen Entity Contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualEntityContract {
    pub authoritative_entity_id: String,
    pub mirror_entity_id: String,
    pub entity_version: u64,
    pub source_loader: LoaderKind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntityPose {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

/// N-7: Linear position + shortest-arc yaw interpolation.
pub fn interpolate_pose(prev: EntityPose, curr: EntityPose, alpha: f64) -> EntityPose {
    let a = alpha.clamp(0.0, 1.0);
    let mut yaw_diff = (curr.yaw - prev.yaw) % 360.0;
    if yaw_diff >= 180.0 {
        yaw_diff -= 360.0;
    } else if yaw_diff < -180.0 {
        yaw_diff += 360.0;
    }
    EntityPose {
        x: prev.x + (curr.x - prev.x) * a,
        y: prev.y + (curr.y - prev.y) * a,
        z: prev.z + (curr.z - prev.z) * a,
        yaw: prev.yaw + yaw_diff * (a as f32),
        pitch: prev.pitch + (curr.pitch - prev.pitch) * (a as f32),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisualAuthorityError {
    NonFabricAuthorityRejected(LoaderKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileOutcome {
    Created,
    UpdatedSmooth,
    ReconciledDrift,
    StaleOrDuplicateIgnored,
}

#[derive(Debug, Clone)]
pub struct MirrorEntityRecord {
    pub contract: VisualEntityContract,
    pub prev_pose: EntityPose,
    pub curr_pose: EntityPose,
    pub hp: i32,
}

/// N-5..N-10: Visual mirror reconciliation & drift correction (fail-closed on non-Fabric authority).
#[derive(Debug, Default)]
pub struct VisualReconciliationEngine {
    mirrors: HashMap<String, MirrorEntityRecord>,
    pub drift_reconciliations: u64,
    pub rejected_non_fabric_writes: u64,
}

impl VisualReconciliationEngine {
    pub fn apply_authoritative_update(
        &mut self,
        contract: VisualEntityContract,
        pose: EntityPose,
        hp: i32,
    ) -> Result<ReconcileOutcome, VisualAuthorityError> {
        if contract.source_loader != LoaderKind::Fabric {
            self.rejected_non_fabric_writes += 1;
            return Err(VisualAuthorityError::NonFabricAuthorityRejected(
                contract.source_loader,
            ));
        }
        if let Some(existing) = self.mirrors.get_mut(&contract.authoritative_entity_id) {
            if contract.entity_version <= existing.contract.entity_version {
                return Ok(ReconcileOutcome::StaleOrDuplicateIgnored);
            }
            let dx = pose.x - existing.curr_pose.x;
            let dy = pose.y - existing.curr_pose.y;
            let dz = pose.z - existing.curr_pose.z;
            let dist_sq = dx * dx + dy * dy + dz * dz;
            let drifted = dist_sq > 64.0 || existing.hp != hp;
            existing.prev_pose = if drifted { pose } else { existing.curr_pose };
            existing.curr_pose = pose;
            existing.hp = hp;
            existing.contract.entity_version = contract.entity_version;
            if drifted {
                self.drift_reconciliations += 1;
                Ok(ReconcileOutcome::ReconciledDrift)
            } else {
                Ok(ReconcileOutcome::UpdatedSmooth)
            }
        } else {
            self.mirrors.insert(
                contract.authoritative_entity_id.clone(),
                MirrorEntityRecord {
                    contract,
                    prev_pose: pose,
                    curr_pose: pose,
                    hp,
                },
            );
            Ok(ReconcileOutcome::Created)
        }
    }

    pub fn despawn(&mut self, authoritative_entity_id: &str) -> bool {
        self.mirrors.remove(authoritative_entity_id).is_some()
    }

    pub fn mirror_count(&self) -> usize {
        self.mirrors.len()
    }
}

/// N-13 / N-14: Frozen Render & Coordinate Contract (logical, screen, display, Retina scale).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayScaleProfile {
    pub display_id: u32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
    pub scale_factor: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MappedOverlayCoords {
    pub display_id: u32,
    pub scale_factor: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub screen_w: f64,
    pub screen_h: f64,
    pub backing_w: f64,
    pub backing_h: f64,
}

pub fn map_logical_to_screen_overlay(
    logical_window_origin_x: f64,
    logical_window_origin_y: f64,
    local_gui: LogicalRect,
    display: DisplayScaleProfile,
) -> Option<MappedOverlayCoords> {
    if display.scale_factor <= 0.0 || local_gui.width <= 0.0 || local_gui.height <= 0.0 {
        return None;
    }
    let sx = logical_window_origin_x + local_gui.x;
    let sy = logical_window_origin_y + local_gui.y;
    if sx < display.origin_x
        || sy < display.origin_y
        || sx + local_gui.width > display.origin_x + display.width
        || sy + local_gui.height > display.origin_y + display.height
    {
        return None;
    }
    Some(MappedOverlayCoords {
        display_id: display.display_id,
        scale_factor: display.scale_factor,
        screen_x: sx,
        screen_y: sy,
        screen_w: local_gui.width,
        screen_h: local_gui.height,
        backing_w: local_gui.width * display.scale_factor,
        backing_h: local_gui.height * display.scale_factor,
    })
}

/// N-16: Mechanical GUI Bridge spec (NeoForge GUI composited over Fabric window without AX mutation).
#[derive(Debug, Clone, PartialEq)]
pub struct MechanicalGuiOverlaySpec {
    pub screen_id: String,
    pub gui_open: bool,
    pub target_fabric_window_id: u64,
    pub coords: MappedOverlayCoords,
    pub read_only_to_fabric_world: bool,
}

/// N-20: Six-stage Visual Runtime Certification Readiness (never auto-promoted by mocks).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageNCertificationReadiness {
    pub client_verified: bool,
    pub world_visual_verified: bool,
    pub render_verified: bool,
    pub gui_integration_verified: bool,
    pub recovery_verified: bool,
    pub real_graphical_client_evidence: bool,
}

impl StageNCertificationReadiness {
    pub fn visual_runtime_verified(
        &self,
        mutation_gate_enabled: bool,
        transaction_ready: bool,
        ax_executor_enabled: bool,
    ) -> bool {
        !mutation_gate_enabled
            && !transaction_ready
            && !ax_executor_enabled
            && self.client_verified
            && self.world_visual_verified
            && self.render_verified
            && self.gui_integration_verified
            && self.recovery_verified
            && self.real_graphical_client_evidence
    }
}

/// Real macOS CGWindow PNG capture evidence for Stage N+1 (`N+1-06`, `N+1-16`, `N+1-17`, `N+1-20`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowCaptureEvidence {
    pub label: String,
    pub window_id: u32,
    pub pid: u32,
    pub png_path: String,
    pub width: u32,
    pub height: u32,
    pub file_bytes: usize,
    pub idat_bytes: usize,
    pub non_blank_verified: bool,
}

/// Validates a captured PNG file's signature, IHDR dimensions, and IDAT payload entropy.
pub fn verify_png_capture(
    label: &str,
    window_id: u32,
    pid: u32,
    png_path: &std::path::Path,
) -> Result<WindowCaptureEvidence, String> {
    let bytes = std::fs::read(png_path)
        .map_err(|err| format!("failed to read PNG {}: {err}", png_path.display()))?;
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 33 || &bytes[..8] != PNG_SIG {
        return Err(format!("invalid PNG header in {}", png_path.display()));
    }
    if &bytes[12..16] != b"IHDR" {
        return Err(format!("missing IHDR chunk in {}", png_path.display()));
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width < 64 || height < 48 {
        return Err(format!(
            "captured window {} too small ({width}x{height})",
            png_path.display()
        ));
    }

    let mut offset = 8usize;
    let mut idat_bytes = 0usize;
    let mut distinct_bytes = [false; 256];
    while offset + 12 <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let data_start = offset + 8;
        let data_end = data_start.saturating_add(len);
        if data_end + 4 > bytes.len() {
            break;
        }
        if chunk_type == b"IDAT" {
            idat_bytes += len;
            for &b in &bytes[data_start..data_end] {
                distinct_bytes[b as usize] = true;
            }
        }
        offset = data_end + 4;
    }

    let distinct_count = distinct_bytes.iter().filter(|&&seen| seen).count();
    let non_blank_verified = idat_bytes >= 512 && distinct_count >= 32;
    if !non_blank_verified {
        return Err(format!(
            "captured PNG {} appears blank/uniform (idat_bytes={idat_bytes}, distinct={distinct_count})",
            png_path.display()
        ));
    }

    Ok(WindowCaptureEvidence {
        label: label.to_owned(),
        window_id,
        pid,
        png_path: png_path.display().to_string(),
        width,
        height,
        file_bytes: bytes.len(),
        idat_bytes,
        non_blank_verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn n1_n4_client_session_identity_and_epoch_fail_closed() {
        let mut reg = ClientSessionRegistry::new("sess-n1", 3, 1);
        let ok_client = DiscoveredClientProcess {
            loader: LoaderKind::Fabric,
            pid: 31001,
            pid_version: 11,
            process_start_time_ns: 999_000,
            window_id: Some(4096),
            identity: VisualRuntimeIdentity {
                session_id: "sess-n1".to_owned(),
                state_version: 1,
                topology_epoch: 3,
                world_epoch: 1,
            },
        };
        assert!(reg.bind_client(ok_client.clone()).is_ok());

        let mut stale_topo = ok_client;
        stale_topo.loader = LoaderKind::NeoForge;
        stale_topo.identity.topology_epoch = 2;
        assert_eq!(
            reg.bind_client(stale_topo),
            Err(VisualSessionError::StaleTopologyEpoch {
                expected: 3,
                got: 2
            })
        );

        reg.bump_topology_epoch(4);
        assert_eq!(reg.active_client_count(), 0);
    }

    #[test]
    fn n5_n10_interpolation_reconciliation_and_non_fabric_rejection() {
        let p0 = EntityPose { x: 0.0, y: 64.0, z: 0.0, yaw: 170.0, pitch: 0.0 };
        let p1 = EntityPose { x: 10.0, y: 64.0, z: 0.0, yaw: -170.0, pitch: 10.0 };
        let mid = interpolate_pose(p0, p1, 0.5);
        assert!((mid.x - 5.0).abs() < 1e-6);
        // Shortest arc across +-180 passes through 180
        assert!((mid.yaw - 180.0).abs() < 1e-3);

        let mut engine = VisualReconciliationEngine::default();
        // Forge cannot publish authoritative visual entity state
        let forge_res = engine.apply_authoritative_update(
            VisualEntityContract {
                authoritative_entity_id: "mob-1".to_owned(),
                mirror_entity_id: "mirror-1".to_owned(),
                entity_version: 1,
                source_loader: LoaderKind::Forge,
            },
            p0,
            20,
        );
        assert_eq!(
            forge_res,
            Err(VisualAuthorityError::NonFabricAuthorityRejected(LoaderKind::Forge))
        );
        assert_eq!(engine.rejected_non_fabric_writes, 1);

        // Fabric create -> smooth update -> drift reconcile -> despawn
        assert_eq!(
            engine
                .apply_authoritative_update(
                    VisualEntityContract {
                        authoritative_entity_id: "mob-1".to_owned(),
                        mirror_entity_id: "mirror-1".to_owned(),
                        entity_version: 1,
                        source_loader: LoaderKind::Fabric,
                    },
                    p0,
                    20,
                )
                .unwrap(),
            ReconcileOutcome::Created
        );
        assert_eq!(
            engine
                .apply_authoritative_update(
                    VisualEntityContract {
                        authoritative_entity_id: "mob-1".to_owned(),
                        mirror_entity_id: "mirror-1".to_owned(),
                        entity_version: 2,
                        source_loader: LoaderKind::Fabric,
                    },
                    EntityPose { x: 100.0, y: 64.0, z: 0.0, yaw: 0.0, pitch: 0.0 },
                    15,
                )
                .unwrap(),
            ReconcileOutcome::ReconciledDrift
        );
        assert_eq!(engine.drift_reconciliations, 1);
        assert!(engine.despawn("mob-1"));
        assert_eq!(engine.mirror_count(), 0);
    }

    #[test]
    fn n13_n16_retina_coordinate_mapping_and_certification_gate() {
        let retina = DisplayScaleProfile {
            display_id: 1,
            origin_x: 0.0,
            origin_y: 0.0,
            width: 1728.0,
            height: 1117.0,
            scale_factor: 2.0,
        };
        let mapped = map_logical_to_screen_overlay(
            100.0,
            80.0,
            LogicalRect { x: 20.0, y: 30.0, width: 320.0, height: 180.0 },
            retina,
        )
        .expect("within Retina display");
        assert_eq!(mapped.screen_x, 120.0);
        assert_eq!(mapped.screen_y, 110.0);
        assert_eq!(mapped.backing_w, 640.0);
        assert_eq!(mapped.backing_h, 360.0);

        let gui = MechanicalGuiOverlaySpec {
            screen_id: "create:mechanical_press".to_owned(),
            gui_open: true,
            target_fabric_window_id: 4096,
            coords: mapped,
            read_only_to_fabric_world: true,
        };
        assert!(gui.read_only_to_fabric_world);

        // N-20: Simulated tests alone cannot certify visual_runtime_verified
        let mut ready = StageNCertificationReadiness {
            client_verified: true,
            world_visual_verified: true,
            render_verified: true,
            gui_integration_verified: true,
            recovery_verified: true,
            real_graphical_client_evidence: false,
        };
        assert!(!ready.visual_runtime_verified(false, false, false));
        ready.real_graphical_client_evidence = true;
        assert!(ready.visual_runtime_verified(false, false, false));
        // Any mutation gate enabled blocks certification
        assert!(!ready.visual_runtime_verified(true, false, false));
    }
}

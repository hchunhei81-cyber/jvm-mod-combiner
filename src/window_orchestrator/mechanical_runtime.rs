use std::collections::{HashMap, HashSet};

use crate::window_orchestrator::lifecycle::LoaderKind;

/// O-17: Supported mechanical protocol & Create mod version boundaries (fail-closed).
pub const MECHANICAL_PROTOCOL_VERSION: u32 = 1;
pub const SUPPORTED_CREATE_MOD_IDS: &[&str] = &["create", "create-fabric", "create_neoforge"];

/// O-1 / O-2: Discovered mod entry mapped to an explicit loader without cross-loader JAR mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModEntry {
    pub mod_id: String,
    pub version: String,
    pub loader: LoaderKind,
    pub sha256_prefix: String,
    pub read_only_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatibilityError {
    UnknownMod(String),
    UnsupportedVersion { mod_id: String, version: String },
    IncompatibleProtocol { expected: u32, got: u32 },
    CrossLoaderJarMutationDetected(String),
}

/// O-17: Validates mod identity, version format, read-only integrity, and protocol version (fail-closed).
pub fn validate_mechanical_compatibility(
    entry: &DiscoveredModEntry,
    protocol_version: u32,
) -> Result<(), CompatibilityError> {
    if protocol_version != MECHANICAL_PROTOCOL_VERSION {
        return Err(CompatibilityError::IncompatibleProtocol {
            expected: MECHANICAL_PROTOCOL_VERSION,
            got: protocol_version,
        });
    }
    if !entry.read_only_verified {
        return Err(CompatibilityError::CrossLoaderJarMutationDetected(
            entry.mod_id.clone(),
        ));
    }
    if !SUPPORTED_CREATE_MOD_IDS.contains(&entry.mod_id.as_str()) {
        return Err(CompatibilityError::UnknownMod(entry.mod_id.clone()));
    }
    // Require semantic major.minor(.patch) starting with supported Create 0.5 / 6.0 / 21.x series
    let valid_ver = entry.version.starts_with("0.5.")
        || entry.version.starts_with("6.0.")
        || entry.version.starts_with("21.");
    if !valid_ver {
        return Err(CompatibilityError::UnsupportedVersion {
            mod_id: entry.mod_id.clone(),
            version: entry.version.clone(),
        });
    }
    Ok(())
}

/// O-3: Recognized Create mechanical block/entity types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MechanicalKind {
    MechanicalPress,
    WaterWheel,
    MechanicalMixer,
    Cogwheel,
}

impl MechanicalKind {
    pub fn from_block_id(id: &str) -> Option<Self> {
        match id {
            "create:mechanical_press" => Some(Self::MechanicalPress),
            "create:water_wheel" => Some(Self::WaterWheel),
            "create:mechanical_mixer" => Some(Self::MechanicalMixer),
            "create:cogwheel" => Some(Self::Cogwheel),
            _ => None,
        }
    }

    pub fn block_id(self) -> &'static str {
        match self {
            Self::MechanicalPress => "create:mechanical_press",
            Self::WaterWheel => "create:water_wheel",
            Self::MechanicalMixer => "create:mechanical_mixer",
            Self::Cogwheel => "create:cogwheel",
        }
    }
}

/// O-4: Authoritative Create mechanical state (Fabric owns simulation).
#[derive(Debug, Clone, PartialEq)]
pub struct MechanicalStateModel {
    pub entity_id: String,
    pub kind: MechanicalKind,
    pub rpm: f64,
    pub angle_deg: f64,
    pub stress_units: u32,
    pub stress_capacity: u32,
    pub progress: f64,
    pub powered: bool,
    pub active_recipe_id: String,
    pub world_epoch: u64,
    pub state_version: u64,
}

impl MechanicalStateModel {
    pub fn is_overstressed(&self) -> bool {
        self.stress_units > self.stress_capacity
    }
}

/// O-7: Shortest-arc rotational angle interpolation in [0, 360) for smooth mechanical rendering.
pub fn interpolate_mechanical_angle(prev_deg: f64, next_deg: f64, alpha: f64) -> f64 {
    let t = alpha.clamp(0.0, 1.0);
    let mut delta = (next_deg - prev_deg).rem_euclid(360.0);
    if delta > 180.0 {
        delta -= 360.0;
    }
    (prev_deg + delta * t).rem_euclid(360.0)
}

/// O-8 / O-9 / O-10: Mechanical interaction request & authoritative settlement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MechanicalAction {
    TriggerPress,
    InsertItem(String),
    ToggleClutch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MechanicalInteractionRequest {
    pub request_id: String,
    pub session_id: String,
    pub client_loader: LoaderKind,
    pub target_entity_id: String,
    pub action: MechanicalAction,
    pub expected_state_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MechanicalConfirmStatus {
    Applied,
    DuplicateIgnored,
    RejectedAuthority,
    RejectedStaleVersion,
    RejectedStressOverload,
    RejectedUnknownEntity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MechanicalInteractionConfirm {
    pub request_id: String,
    pub target_entity_id: String,
    pub status: MechanicalConfirmStatus,
    pub new_state_version: u64,
}

/// O-4 / O-6 / O-9 / O-10: Fabric authoritative mechanical coordinator with idempotency.
#[derive(Debug, Clone, Default)]
pub struct AuthoritativeMechanicalEngine {
    pub entities: HashMap<String, MechanicalStateModel>,
    pub processed_requests: HashMap<String, MechanicalInteractionConfirm>,
    pub rejected_non_fabric_writes: u64,
    pub duplicate_suppressions: u64,
}

impl AuthoritativeMechanicalEngine {
    pub fn upsert_authoritative(
        &mut self,
        source_loader: LoaderKind,
        state: MechanicalStateModel,
    ) -> Result<(), MechanicalConfirmStatus> {
        if source_loader != LoaderKind::Fabric {
            self.rejected_non_fabric_writes += 1;
            return Err(MechanicalConfirmStatus::RejectedAuthority);
        }
        self.entities.insert(state.entity_id.clone(), state);
        Ok(())
    }

    pub fn settle_interaction(
        &mut self,
        req: &MechanicalInteractionRequest,
    ) -> MechanicalInteractionConfirm {
        if let Some(prev) = self.processed_requests.get(&req.request_id) {
            self.duplicate_suppressions += 1;
            return MechanicalInteractionConfirm {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: MechanicalConfirmStatus::DuplicateIgnored,
                new_state_version: prev.new_state_version,
            };
        }
        if req.client_loader == LoaderKind::Forge {
            self.rejected_non_fabric_writes += 1;
            let confirm = MechanicalInteractionConfirm {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: MechanicalConfirmStatus::RejectedAuthority,
                new_state_version: 0,
            };
            self.processed_requests
                .insert(req.request_id.clone(), confirm.clone());
            return confirm;
        }
        let Some(entity) = self.entities.get_mut(&req.target_entity_id) else {
            return MechanicalInteractionConfirm {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: MechanicalConfirmStatus::RejectedUnknownEntity,
                new_state_version: 0,
            };
        };
        if entity.state_version != req.expected_state_version {
            return MechanicalInteractionConfirm {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: MechanicalConfirmStatus::RejectedStaleVersion,
                new_state_version: entity.state_version,
            };
        }
        if entity.is_overstressed() {
            return MechanicalInteractionConfirm {
                request_id: req.request_id.clone(),
                target_entity_id: req.target_entity_id.clone(),
                status: MechanicalConfirmStatus::RejectedStressOverload,
                new_state_version: entity.state_version,
            };
        }

        match &req.action {
            MechanicalAction::TriggerPress => {
                entity.progress = (entity.progress + 0.5).min(1.0);
            }
            MechanicalAction::InsertItem(item) => {
                entity.active_recipe_id = item.clone();
                entity.progress = 0.0;
            }
            MechanicalAction::ToggleClutch => {
                entity.powered = !entity.powered;
                if !entity.powered {
                    entity.rpm = 0.0;
                }
            }
        }
        entity.state_version += 1;
        let confirm = MechanicalInteractionConfirm {
            request_id: req.request_id.clone(),
            target_entity_id: req.target_entity_id.clone(),
            status: MechanicalConfirmStatus::Applied,
            new_state_version: entity.state_version,
        };
        self.processed_requests
            .insert(req.request_id.clone(), confirm.clone());
        confirm
    }

    pub fn invalidate_world_epoch(&mut self, new_world_epoch: u64) -> usize {
        let before = self.entities.len();
        self.entities.retain(|_, v| v.world_epoch == new_world_epoch);
        before.saturating_sub(self.entities.len())
    }
}

/// O-12: Mechanical GUI Input Router — visual overlay != input authorization!
/// Every input event requires explicit target window ID, session ID, topology epoch, and authorized loader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiInputEvent {
    pub source_loader: LoaderKind,
    pub session_id: String,
    pub topology_epoch: u64,
    pub target_window_id: u64,
    pub overlay_covered: bool,
    pub input_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputRouteDecision {
    RoutedToAuthoritativeController,
    RejectedOverlayNotAuthorized,
    RejectedUnboundWindow,
    RejectedStaleTopologyEpoch,
    RejectedSessionMismatch,
    RejectedIsolatedLoader(LoaderKind),
}

#[derive(Debug, Clone)]
pub struct MechanicalGuiInputRouter {
    pub active_session_id: String,
    pub active_topology_epoch: u64,
    pub authorized_window_ids: HashSet<u64>,
    pub interactive_input_authorized: bool,
    pub rejected_inputs: u64,
}

impl MechanicalGuiInputRouter {
    pub fn new(session_id: impl Into<String>, topology_epoch: u64) -> Self {
        Self {
            active_session_id: session_id.into(),
            active_topology_epoch: topology_epoch,
            authorized_window_ids: HashSet::new(),
            interactive_input_authorized: false,
            rejected_inputs: 0,
        }
    }

    pub fn route_input(&mut self, evt: &GuiInputEvent) -> InputRouteDecision {
        if evt.source_loader == LoaderKind::Forge {
            self.rejected_inputs += 1;
            return InputRouteDecision::RejectedIsolatedLoader(LoaderKind::Forge);
        }
        if evt.session_id != self.active_session_id {
            self.rejected_inputs += 1;
            return InputRouteDecision::RejectedSessionMismatch;
        }
        if evt.topology_epoch != self.active_topology_epoch {
            self.rejected_inputs += 1;
            return InputRouteDecision::RejectedStaleTopologyEpoch;
        }
        if !self.authorized_window_ids.contains(&evt.target_window_id) {
            self.rejected_inputs += 1;
            return InputRouteDecision::RejectedUnboundWindow;
        }
        // Visual overlay alone NEVER grants input forwarding authorization.
        if !self.interactive_input_authorized {
            self.rejected_inputs += 1;
            return InputRouteDecision::RejectedOverlayNotAuthorized;
        }
        InputRouteDecision::RoutedToAuthoritativeController
    }
}

/// O-20: Cross-Loader Mechanical Runtime Certification Readiness.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageOCertificationReadiness {
    pub mod_discovery_verified: bool,
    pub create_state_authority_verified: bool,
    pub idempotent_interaction_verified: bool,
    pub gui_input_boundary_verified: bool,
    pub world_gui_consistency_verified: bool,
    pub recovery_and_fault_injection_verified: bool,
}

impl StageOCertificationReadiness {
    pub fn cross_loader_mechanical_verified(
        &self,
        mutation_gate_enabled: bool,
        transaction_ready: bool,
        ax_executor_enabled: bool,
    ) -> bool {
        !mutation_gate_enabled
            && !transaction_ready
            && !ax_executor_enabled
            && self.mod_discovery_verified
            && self.create_state_authority_verified
            && self.idempotent_interaction_verified
            && self.gui_input_boundary_verified
            && self.world_gui_consistency_verified
            && self.recovery_and_fault_injection_verified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn o1_o3_o17_mod_compatibility_and_block_recognition_fail_closed() {
        let valid = DiscoveredModEntry {
            mod_id: "create".to_owned(),
            version: "6.0.4".to_owned(),
            loader: LoaderKind::NeoForge,
            sha256_prefix: "deadbeef".to_owned(),
            read_only_verified: true,
        };
        assert!(validate_mechanical_compatibility(&valid, MECHANICAL_PROTOCOL_VERSION).is_ok());

        let unknown = DiscoveredModEntry {
            mod_id: "unknown_mod".to_owned(),
            ..valid.clone()
        };
        assert_eq!(
            validate_mechanical_compatibility(&unknown, MECHANICAL_PROTOCOL_VERSION),
            Err(CompatibilityError::UnknownMod("unknown_mod".to_owned()))
        );

        assert_eq!(
            validate_mechanical_compatibility(&valid, 99),
            Err(CompatibilityError::IncompatibleProtocol {
                expected: 1,
                got: 99
            })
        );
        assert_eq!(
            MechanicalKind::from_block_id("create:mechanical_press"),
            Some(MechanicalKind::MechanicalPress)
        );
        assert_eq!(MechanicalKind::from_block_id("unknown:block"), None);
    }

    #[test]
    fn o4_o10_mechanical_authority_idempotency_and_angle_interpolation() {
        let mid = interpolate_mechanical_angle(350.0, 10.0, 0.5);
        assert!((mid - 0.0).abs() < 1e-6);

        let mut engine = AuthoritativeMechanicalEngine::default();
        let press = MechanicalStateModel {
            entity_id: "press-1".to_owned(),
            kind: MechanicalKind::MechanicalPress,
            rpm: 32.0,
            angle_deg: 0.0,
            stress_units: 256,
            stress_capacity: 512,
            progress: 0.0,
            powered: true,
            active_recipe_id: "minecraft:iron_ingot".to_owned(),
            world_epoch: 1,
            state_version: 1,
        };
        assert_eq!(
            engine.upsert_authoritative(LoaderKind::NeoForge, press.clone()),
            Err(MechanicalConfirmStatus::RejectedAuthority)
        );
        assert!(engine.upsert_authoritative(LoaderKind::Fabric, press).is_ok());

        let req = MechanicalInteractionRequest {
            request_id: "req-o8-1".to_owned(),
            session_id: "sess-o".to_owned(),
            client_loader: LoaderKind::NeoForge,
            target_entity_id: "press-1".to_owned(),
            action: MechanicalAction::TriggerPress,
            expected_state_version: 1,
        };
        let first = engine.settle_interaction(&req);
        assert_eq!(first.status, MechanicalConfirmStatus::Applied);
        assert_eq!(first.new_state_version, 2);

        let dup = engine.settle_interaction(&req);
        assert_eq!(dup.status, MechanicalConfirmStatus::DuplicateIgnored);
        assert_eq!(dup.new_state_version, 2);
        assert_eq!(engine.duplicate_suppressions, 1);
    }

    #[test]
    fn o12_gui_input_routing_rejects_overlay_without_explicit_authorization() {
        let mut router = MechanicalGuiInputRouter::new("sess-o", 3);
        router.authorized_window_ids.insert(32873);

        let evt = GuiInputEvent {
            source_loader: LoaderKind::NeoForge,
            session_id: "sess-o".to_owned(),
            topology_epoch: 3,
            target_window_id: 32873,
            overlay_covered: true,
            input_kind: "mouse_click".to_owned(),
        };
        // Even when overlay_covered=true, interactive_input_authorized=false blocks forwarding
        assert_eq!(
            router.route_input(&evt),
            InputRouteDecision::RejectedOverlayNotAuthorized
        );

        let forge_evt = GuiInputEvent {
            source_loader: LoaderKind::Forge,
            ..evt.clone()
        };
        assert_eq!(
            router.route_input(&forge_evt),
            InputRouteDecision::RejectedIsolatedLoader(LoaderKind::Forge)
        );

        router.interactive_input_authorized = true;
        assert_eq!(
            router.route_input(&evt),
            InputRouteDecision::RoutedToAuthoritativeController
        );
    }

    #[test]
    fn o20_certification_gate_requires_all_mutation_gates_disabled() {
        let ready = StageOCertificationReadiness {
            mod_discovery_verified: true,
            create_state_authority_verified: true,
            idempotent_interaction_verified: true,
            gui_input_boundary_verified: true,
            world_gui_consistency_verified: true,
            recovery_and_fault_injection_verified: true,
        };
        assert!(ready.cross_loader_mechanical_verified(false, false, false));
        assert!(!ready.cross_loader_mechanical_verified(true, false, false));
        assert!(!ready.cross_loader_mechanical_verified(false, true, false));
        assert!(!ready.cross_loader_mechanical_verified(false, false, true));
    }
}

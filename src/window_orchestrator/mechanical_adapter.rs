use serde::{Deserialize, Serialize};

use super::core_mechanical_loop::{
    AuthoritativeMechanicalState, BusLoaderIdentity, BusRouteDecision, FabricMechanicalPublisher,
    MechanicalBusEnvelope, MechanicalCrossJvmBus, MechanicalMessageKind, MechanicalOpOutcome,
    MechanicalOpRequest, NeoForgeMechanicalGuiView, NeoForgeMechanicalMirror,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterCapabilities {
    pub mod_id: String,
    pub supports_rpm_su: bool,
    pub supports_recipe_progress: bool,
    pub real_mod_jar_calibrated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuiOperationIntent {
    pub request_id: String,
    pub structure_id: String,
    pub action: String,
    pub expected_version: u64,
    pub expected_nonce: u64,
}

pub trait MechanicalAdapter {
    fn mod_id(&self) -> &str;
    fn capabilities(&self) -> AdapterCapabilities;
    fn read_standardized_state(&self, authority_epoch: u64) -> AuthoritativeMechanicalState;
    fn translate_intent(&self, intent: &GuiOperationIntent) -> MechanicalOpRequest;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateMechanicalAdapter {
    pub structure_id: String,
    pub structure_version: u64,
    pub assembly_nonce: u64,
    pub rpm: i32,
    pub stress_su: u32,
    pub capacity_su: u32,
    pub recipe_progress_pct: u8,
    pub real_create_jar_calibrated: bool,
}

impl CreateMechanicalAdapter {
    pub fn new(
        structure_id: impl Into<String>,
        structure_version: u64,
        assembly_nonce: u64,
        rpm: i32,
        stress_su: u32,
        capacity_su: u32,
        recipe_progress_pct: u8,
    ) -> Self {
        Self {
            structure_id: structure_id.into(),
            structure_version,
            assembly_nonce,
            rpm,
            stress_su,
            capacity_su,
            recipe_progress_pct,
            real_create_jar_calibrated: false,
        }
    }
}

impl MechanicalAdapter for CreateMechanicalAdapter {
    fn mod_id(&self) -> &str {
        "create"
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            mod_id: "create".to_string(),
            supports_rpm_su: true,
            supports_recipe_progress: true,
            real_mod_jar_calibrated: self.real_create_jar_calibrated,
        }
    }

    fn read_standardized_state(&self, authority_epoch: u64) -> AuthoritativeMechanicalState {
        AuthoritativeMechanicalState {
            structure_id: self.structure_id.clone(),
            structure_version: self.structure_version,
            assembly_nonce: self.assembly_nonce,
            authority_epoch,
            rpm: self.rpm,
            stress_su: self.stress_su,
            capacity_su: self.capacity_su,
            overstressed: self.stress_su > self.capacity_su,
            recipe_progress_pct: self.recipe_progress_pct.min(100),
        }
    }

    fn translate_intent(&self, intent: &GuiOperationIntent) -> MechanicalOpRequest {
        MechanicalOpRequest {
            request_id: intent.request_id.clone(),
            structure_id: intent.structure_id.clone(),
            expected_version: intent.expected_version,
            expected_nonce: intent.expected_nonce,
            op_kind: format!("create:{}", intent.action),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveMechanicalGuiBinding {
    pub view: Option<NeoForgeMechanicalGuiView>,
    pub databus_connected: bool,
    pub stale_data: bool,
    pub structure_invalidated: bool,
    pub permission_denied_reason: Option<String>,
}

impl LiveMechanicalGuiBinding {
    pub fn from_mirror(
        mirror: &NeoForgeMechanicalMirror,
        structure_id: &str,
        databus_connected: bool,
        stale_data: bool,
    ) -> Self {
        let view = mirror.gui_view(structure_id);
        let structure_invalidated = view.is_none();
        Self {
            view,
            databus_connected,
            stale_data,
            structure_invalidated,
            permission_denied_reason: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntentDispatchResult {
    Settled(MechanicalOpOutcome),
    RejectedByBus(BusRouteDecision),
    TimeoutQueryRequired,
}

pub fn dispatch_gui_intent(
    adapter: &dyn MechanicalAdapter,
    intent: &GuiOperationIntent,
    bus: &mut MechanicalCrossJvmBus,
    fabric: &mut FabricMechanicalPublisher,
    neoforge: &mut NeoForgeMechanicalMirror,
    seq: u64,
    simulate_timeout: bool,
) -> IntentDispatchResult {
    let req = adapter.translate_intent(intent);
    let env = MechanicalBusEnvelope {
        protocol_version: 1,
        session_generation: bus.current_generation,
        authority_epoch: bus.current_epoch,
        sequence: seq,
        request_id: req.request_id.clone(),
        structure_id: req.structure_id.clone(),
        structure_version: req.expected_version,
        assembly_nonce: req.expected_nonce,
        kind: MechanicalMessageKind::MechanicalOperationRequest,
    };
    let route = bus.route(BusLoaderIdentity::NeoForge, &env);
    if route != BusRouteDecision::Accepted {
        return IntentDispatchResult::RejectedByBus(route);
    }
    if simulate_timeout {
        return IntentDispatchResult::TimeoutQueryRequired;
    }
    let outcome = fabric.settle_request(&req);
    if let Some(updated) = fabric.structures.get(&req.structure_id).cloned() {
        let _ = neoforge.apply_state(updated);
    }
    IntentDispatchResult::Settled(outcome)
}

#[derive(Debug, Default)]
pub struct CreateStructureDiscovery {
    pub active_structures: std::collections::BTreeMap<String, (u64, u64)>,
}

impl CreateStructureDiscovery {
    pub fn discover_or_rebuild(&mut self, structure_id: &str, new_nonce: u64) -> (u64, u64) {
        let entry = self
            .active_structures
            .entry(structure_id.to_string())
            .and_modify(|(ver, nonce)| {
                *ver += 1;
                *nonce = new_nonce;
            })
            .or_insert((1, new_nonce));
        *entry
    }

    pub fn disassemble(&mut self, structure_id: &str) -> bool {
        self.active_structures.remove(structure_id).is_some()
    }
}

pub fn extract_and_publish_live_state(
    adapter: &CreateMechanicalAdapter,
    bus: &mut MechanicalCrossJvmBus,
    fabric: &mut FabricMechanicalPublisher,
    neoforge: &mut NeoForgeMechanicalMirror,
    seq: u64,
) -> bool {
    let state = fabric.publish_state(
        &adapter.structure_id,
        adapter.structure_version,
        adapter.assembly_nonce,
        adapter.rpm,
        adapter.stress_su,
        adapter.capacity_su,
        adapter.recipe_progress_pct,
    );
    let env = MechanicalBusEnvelope {
        protocol_version: 1,
        session_generation: bus.current_generation,
        authority_epoch: bus.current_epoch,
        sequence: seq,
        request_id: format!("live-state-{seq}"),
        structure_id: state.structure_id.clone(),
        structure_version: state.structure_version,
        assembly_nonce: state.assembly_nonce,
        kind: MechanicalMessageKind::MechanicalState,
    };
    if bus.route(BusLoaderIdentity::Fabric, &env) != BusRouteDecision::Accepted {
        return false;
    }
    neoforge.apply_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m7_to_m10_adapter_gui_and_intent_dispatch_loop() {
        let adapter = CreateMechanicalAdapter::new("create:press-1", 1, 88, 32, 256, 512, 0);
        assert_eq!(adapter.mod_id(), "create");
        assert!(!adapter.capabilities().real_mod_jar_calibrated);

        let mut fabric = FabricMechanicalPublisher::new(2);
        let state = adapter.read_standardized_state(2);
        fabric.structures.insert(state.structure_id.clone(), state.clone());

        let mut neoforge = NeoForgeMechanicalMirror::default();
        assert!(neoforge.apply_state(state));

        let gui = LiveMechanicalGuiBinding::from_mirror(&neoforge, "create:press-1", true, false);
        assert!(gui.databus_connected);
        assert!(!gui.structure_invalidated);
        assert_eq!(gui.view.as_ref().unwrap().rpm_label, "32 RPM");

        let mut bus = MechanicalCrossJvmBus::new(2, 10);
        let intent = GuiOperationIntent {
            request_id: "intent-1".to_string(),
            structure_id: "create:press-1".to_string(),
            action: "trigger_press".to_string(),
            expected_version: 1,
            expected_nonce: 88,
        };
        assert_eq!(
            dispatch_gui_intent(&adapter, &intent, &mut bus, &mut fabric, &mut neoforge, 1, false),
            IntentDispatchResult::Settled(MechanicalOpOutcome::Confirmed)
        );
        // Updated mirror reflects progress_pct = 25
        let gui_after = LiveMechanicalGuiBinding::from_mirror(&neoforge, "create:press-1", true, false);
        assert_eq!(gui_after.view.unwrap().progress_pct, 25);

        // Timeout requires query, not blind retry
        assert_eq!(
            dispatch_gui_intent(&adapter, &intent, &mut bus, &mut fabric, &mut neoforge, 2, true),
            IntentDispatchResult::TimeoutQueryRequired
        );
    }

    #[test]
    fn create_discovery_live_extraction_and_gui_disassemble_lifecycle() {
        let mut discovery = CreateStructureDiscovery::default();
        let (ver, nonce) = discovery.discover_or_rebuild("create:mixer-1", 101);
        assert_eq!((ver, nonce), (1, 101));

        let adapter = CreateMechanicalAdapter::new("create:mixer-1", ver, nonce, 64, 512, 1024, 40);
        let mut fabric = FabricMechanicalPublisher::new(2);
        let mut neoforge = NeoForgeMechanicalMirror::default();
        let mut bus = MechanicalCrossJvmBus::new(2, 10);

        assert!(extract_and_publish_live_state(
            &adapter,
            &mut bus,
            &mut fabric,
            &mut neoforge,
            1
        ));
        let gui = LiveMechanicalGuiBinding::from_mirror(&neoforge, "create:mixer-1", true, false);
        assert_eq!(gui.view.as_ref().unwrap().rpm_label, "64 RPM");
        assert!(!gui.structure_invalidated);

        // Disassemble removes structure and invalidates GUI
        assert!(discovery.disassemble("create:mixer-1"));
        neoforge.mirrored.remove("create:mixer-1");
        let gui_disassembled =
            LiveMechanicalGuiBinding::from_mirror(&neoforge, "create:mixer-1", true, false);
        assert!(gui_disassembled.structure_invalidated);
    }
}

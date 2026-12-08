use super::fake_jvm::FakeJvmCluster;
use super::fake_overlay::FakeOverlayBackend;
use super::fake_window_server::FakeWindowServer;

#[derive(Debug, Clone, Copy)]
pub enum ChaosFault {
    JvmCrash(u32),
    PidReuse(u32),
    OverlayCrash,
    WindowServerLag(usize),
    DisplayHotplug,
}

pub fn apply_chaos_fault(
    fault: ChaosFault,
    jvms: &mut FakeJvmCluster,
    ws: &mut FakeWindowServer,
    overlay: &mut FakeOverlayBackend,
) {
    match fault {
        ChaosFault::JvmCrash(pid) => jvms.crash(pid, 11),
        ChaosFault::PidReuse(pid) => jvms.reuse_pid(pid),
        ChaosFault::OverlayCrash => overlay.crash(),
        ChaosFault::WindowServerLag(polls) => ws.inject_lag(polls),
        ChaosFault::DisplayHotplug => {
            if let Some(first) = ws.displays.first() {
                let mut extra = first.clone();
                extra.display_id = 2;
                extra.is_main = false;
                extra.bounds.x = 1470.0;
                ws.displays.push(extra);
            }
        }
    }
}

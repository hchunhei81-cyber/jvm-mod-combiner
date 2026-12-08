pub struct FakeOverlayBackend {
    pub active: bool,
    pub heartbeat_failures: usize,
    pub instances: Vec<String>,
}

impl FakeOverlayBackend {
    pub fn new() -> Self {
        Self {
            active: true,
            heartbeat_failures: 0,
            instances: vec!["dry-run-overlap".to_owned()],
        }
    }

    pub fn crash(&mut self) {
        self.active = false;
        self.heartbeat_failures += 1;
    }

    pub fn reconnect(&mut self) {
        self.active = true;
    }
}

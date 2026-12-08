pub mod archive;
pub mod assignment;
pub mod compatibility;
pub mod conflict;
pub mod dependency;
pub mod dependency_installer;
pub mod detector;
pub mod launcher;
pub mod manifest;
pub mod metadata;
pub mod report;
pub mod resolver;
pub mod scanner;
pub mod update_executor;
pub mod update_planner;
pub mod version;
pub mod version_resolver;

use std::{io, path::Path};

use compatibility::Environment;
use report::Report;
use resolver::{Resolution, Resolver, ResolverConfig};
use scanner::{scan_dir, ScanResult};

/// One-stop facade: scan -> detect -> resolve -> report.
pub struct ModEngine {
    pub env: Environment,
    pub config: ResolverConfig,
}

pub struct EngineRun {
    pub scan: ScanResult,
    pub resolution: Resolution,
    pub report: Report,
}

impl ModEngine {
    pub fn new(env: Environment) -> Self {
        Self {
            env,
            config: ResolverConfig::default(),
        }
    }

    pub fn with_config(mut self, config: ResolverConfig) -> Self {
        self.config = config;
        self
    }

    pub fn run(&self, dir: &Path, recursive: bool) -> io::Result<EngineRun> {
        let scan = scan_dir(dir, recursive)?;
        let resolution = Resolver::new(&self.env, self.config.clone()).resolve(&scan.mods);
        let report = Report::build(&resolution, &scan);
        Ok(EngineRun {
            scan,
            resolution,
            report,
        })
    }
}

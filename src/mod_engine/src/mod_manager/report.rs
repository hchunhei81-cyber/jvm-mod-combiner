//! Human- and machine-readable result: what went where, and why anything failed.

use std::fmt::Write;

use serde::Serialize;

use super::resolver::{InstanceResolution, Resolution};
use super::scanner::{file_name_of, ScanResult};

#[derive(Debug, Serialize)]
pub struct InstanceSection {
    pub loader: String,
    pub mods: Vec<String>,
    pub load_order: Vec<String>,
    pub cyclic: Vec<String>,
    pub conflicts: Vec<String>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RejectedLine {
    pub file: String,
    pub mod_id: Option<String>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct UnreadableLine {
    pub file: String,
    pub reason: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub minecraft: String,
    pub total_jars: usize,
    pub assigned: usize,
    pub rejected_count: usize,
    pub unreadable_count: usize,
    pub instances: Vec<InstanceSection>,
    pub rejected: Vec<RejectedLine>,
    pub unreadable: Vec<UnreadableLine>,
}

fn section_of(inst: &InstanceResolution) -> InstanceSection {
    InstanceSection {
        loader: inst.loader.to_string(),
        mods: inst
            .mods
            .iter()
            .map(|p| {
                format!(
                    "{} {} [{}]",
                    p.meta.id,
                    p.meta.version,
                    file_name_of(&p.path)
                )
            })
            .collect(),
        load_order: inst.load_order.order.clone(),
        cyclic: inst.load_order.cyclic.clone(),
        conflicts: inst
            .conflicts
            .iter()
            .map(|c| c.description.clone())
            .collect(),
        notes: inst.issues.iter().map(|i| i.describe()).collect(),
        warnings: inst
            .mods
            .iter()
            .flat_map(|p| {
                p.warnings
                    .iter()
                    .map(move |w| format!("{}: {w}", p.meta.id))
            })
            .collect(),
    }
}

impl Report {
    pub fn build(resolution: &Resolution, scan: &ScanResult) -> Self {
        let assigned: usize = resolution.instances.values().map(|i| i.mods.len()).sum();
        Self {
            minecraft: resolution.minecraft.clone(),
            total_jars: scan.mods.len() + scan.failures.len(),
            assigned,
            rejected_count: resolution.rejected.len(),
            unreadable_count: scan.failures.len(),
            instances: resolution.instances.values().map(section_of).collect(),
            rejected: resolution
                .rejected
                .iter()
                .map(|r| RejectedLine {
                    file: file_name_of(&r.path),
                    mod_id: r.mod_id.clone(),
                    reasons: r.reasons.iter().map(ToString::to_string).collect(),
                })
                .collect(),
            unreadable: scan
                .failures
                .iter()
                .map(|f| UnreadableLine {
                    file: file_name_of(&f.path),
                    reason: f.reason.clone(),
                })
                .collect(),
        }
    }

    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Minecraft {}: {} jar(s) -> {} assigned, {} rejected, {} unreadable",
            self.minecraft,
            self.total_jars,
            self.assigned,
            self.rejected_count,
            self.unreadable_count
        );

        for s in &self.instances {
            let _ = writeln!(out, "\n[{}] {} mod(s)", s.loader, s.mods.len());
            section(&mut out, "mods", &s.mods);
            section(&mut out, "load order", &s.load_order);
            section(&mut out, "dependency cycle", &s.cyclic);
            section(&mut out, "CONFLICTS", &s.conflicts);
            section(&mut out, "dependency notes", &s.notes);
            section(&mut out, "warnings", &s.warnings);
        }

        let rejected: Vec<String> = self
            .rejected
            .iter()
            .map(|r| {
                format!(
                    "{} ({}): {}",
                    r.file,
                    r.mod_id.as_deref().unwrap_or("?"),
                    r.reasons.join("; ")
                )
            })
            .collect();
        let unreadable: Vec<String> = self
            .unreadable
            .iter()
            .map(|u| format!("{}: {}", u.file, u.reason))
            .collect();

        let _ = writeln!(out);
        section(&mut out, "REJECTED", &rejected);
        section(&mut out, "UNREADABLE", &unreadable);
        out
    }
}

fn section(out: &mut String, title: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let _ = writeln!(out, "  {title}:");
    for l in lines {
        let _ = writeln!(out, "    - {l}");
    }
}

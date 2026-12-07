//! `META-INF/neoforge.mods.toml` (NeoForge 1.20.5+).

use super::common::*;
use super::forge::parse_mods_toml;

pub struct NeoForgeParser;

fn always_neoforge(_: &[Dependency]) -> LoaderKind {
    LoaderKind::NeoForge
}

impl MetadataParser for NeoForgeParser {
    fn entry_path(&self) -> &'static str {
        "META-INF/neoforge.mods.toml"
    }

    fn parse(&self, content: &str, ctx: &ParseContext) -> Result<Vec<ModMetadata>, MetadataError> {
        parse_mods_toml(content, ctx, always_neoforge)
    }
}

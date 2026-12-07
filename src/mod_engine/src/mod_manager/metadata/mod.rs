pub mod common;
pub mod fabric;
pub mod forge;
pub mod neoforge;

use common::MetadataParser;

/// Registry of every supported metadata format.
pub static PARSERS: [&dyn MetadataParser; 4] = [
    &fabric::FabricParser,
    &forge::ForgeParser,
    &neoforge::NeoForgeParser,
    &forge::LegacyForgeParser,
];

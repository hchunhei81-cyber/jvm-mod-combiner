//! `PRIMARY_WINDOW` selection for `--mode fusion`.
//!
//! Scope (first Branch-B step): this only chooses which loader's window the
//! read-only Overlay HUD anchors to (the "primary interactive window").
//! It does NOT change process launch, headless behaviour, DataBus protocol,
//! state authority, or any security gate. Default is `fabric` (Branch A).

use std::env;

pub const ENV_KEY: &str = "PRIMARY_WINDOW";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryWindow {
    Fabric,
    NeoForge,
}

impl PrimaryWindow {
    /// Loader id as used by window discovery (`record.loader`).
    pub fn loader(self) -> &'static str {
        match self {
            PrimaryWindow::Fabric => "fabric",
            PrimaryWindow::NeoForge => "neoforge",
        }
    }
}

/// Fail-closed parser: unset => Fabric (Branch A); any unknown/empty value => Err.
pub fn parse(raw: Option<&str>) -> Result<PrimaryWindow, String> {
    match raw {
        None => Ok(PrimaryWindow::Fabric),
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "fabric" => Ok(PrimaryWindow::Fabric),
            "neoforge" => Ok(PrimaryWindow::NeoForge),
            other => Err(format!(
                "invalid {ENV_KEY}={other:?}; expected \"fabric\" or \"neoforge\""
            )),
        },
    }
}

pub fn from_env() -> Result<PrimaryWindow, String> {
    match env::var(ENV_KEY) {
        Ok(v) => parse(Some(&v)),
        Err(env::VarError::NotPresent) => parse(None),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{ENV_KEY} is not valid unicode")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_fabric_branch_a() {
        assert_eq!(parse(None), Ok(PrimaryWindow::Fabric));
        assert_eq!(PrimaryWindow::Fabric.loader(), "fabric");
    }

    #[test]
    fn accepts_neoforge_case_insensitive() {
        assert_eq!(parse(Some("neoforge")), Ok(PrimaryWindow::NeoForge));
        assert_eq!(parse(Some(" NeoForge ")), Ok(PrimaryWindow::NeoForge));
        assert_eq!(PrimaryWindow::NeoForge.loader(), "neoforge");
    }

    #[test]
    fn accepts_explicit_fabric() {
        assert_eq!(parse(Some("FABRIC")), Ok(PrimaryWindow::Fabric));
    }

    #[test]
    fn invalid_values_fail_closed() {
        assert!(parse(Some("")).is_err());
        assert!(parse(Some("forge")).is_err());
        assert!(parse(Some("both")).is_err());
        assert!(parse(Some("neoforge;fabric")).is_err());
    }
}

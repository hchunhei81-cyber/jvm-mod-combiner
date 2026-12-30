use serde::{Deserialize, Serialize};

/// Resolved runtime profile for any Minecraft version (exact, minor-series, or generic fallback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McVersionProfile {
    pub raw_version: String,
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub recommended_java_major: u32,
    pub mapping_family: String,
    pub known_exact_profile: bool,
}

impl McVersionProfile {
    /// Parses an arbitrary Minecraft version string (e.g. `1.20.1`, `1.20.4`, `1.21.1`, `1.21.4`, `1.21.5`).
    /// Returns `None` if `major.minor` cannot be parsed.
    pub fn resolve(version: &str) -> Option<Self> {
        let trimmed = version.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut parts = trimmed.split('.');
        let major: u32 = parts.next()?.parse().ok()?;
        let minor: u32 = parts.next()?.parse().ok()?;
        let patch: u32 = parts
            .next()
            .and_then(|p| {
                let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse().ok()
            })
            .unwrap_or(0);

        let recommended_java_major = if major > 1 || (major == 1 && (minor > 20 || (minor == 20 && patch >= 5))) {
            21
        } else {
            17
        };

        let known_exact_profile = matches!(
            (major, minor, patch),
            (1, 20, 1) | (1, 20, 4) | (1, 21, 1) | (1, 21, 4)
        );

        let mapping_family = if major > 1 || (major == 1 && minor >= 21) {
            "mojmap/intermediary"
        } else {
            "mojmap/srg/intermediary"
        }
        .to_string();

        Some(Self {
            raw_version: trimmed.to_string(),
            major,
            minor,
            patch,
            recommended_java_major,
            mapping_family,
            known_exact_profile,
        })
    }

    /// Returns whether the version is expected to support modern NeoForge (1.20.2+).
    pub fn supports_neoforge(&self) -> bool {
        self.major > 1 || (self.major == 1 && (self.minor > 20 || (self.minor == 20 && self.patch >= 2)))
    }
}

#[cfg(test)]
mod tests {
    use super::McVersionProfile;

    #[test]
    fn resolves_known_exact_profiles() {
        let p201 = McVersionProfile::resolve("1.20.1").expect("1.20.1");
        assert_eq!(p201.recommended_java_major, 17);
        assert!(p201.known_exact_profile);
        assert_eq!(p201.mapping_family, "mojmap/srg/intermediary");
        assert!(!p201.supports_neoforge());

        let p204 = McVersionProfile::resolve("1.20.4").expect("1.20.4");
        assert_eq!(p204.recommended_java_major, 17);
        assert!(p204.supports_neoforge());

        let p214 = McVersionProfile::resolve("1.21.4").expect("1.21.4");
        assert_eq!(p214.recommended_java_major, 21);
        assert!(p214.known_exact_profile);
        assert_eq!(p214.mapping_family, "mojmap/intermediary");
        assert!(p214.supports_neoforge());
    }

    #[test]
    fn resolves_arbitrary_future_and_older_versions() {
        let p206 = McVersionProfile::resolve("1.20.6").expect("1.20.6");
        assert_eq!(p206.recommended_java_major, 21);
        assert!(!p206.known_exact_profile);

        let p215 = McVersionProfile::resolve("1.21.5").expect("1.21.5");
        assert_eq!(p215.recommended_java_major, 21);
        assert!(p215.supports_neoforge());

        let p192 = McVersionProfile::resolve("1.19.2").expect("1.19.2");
        assert_eq!(p192.recommended_java_major, 17);
        assert!(!p192.supports_neoforge());

        assert!(McVersionProfile::resolve("").is_none());
        assert!(McVersionProfile::resolve("invalid").is_none());
    }
}

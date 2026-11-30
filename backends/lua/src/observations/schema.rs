//! Reviewed host-binding observations and profile/version provenance for
//! `flick/lua` foreign metadata (`flick.lua-ffi@0.1.0`).
//!
//! Covers snapshot vs. dynamic lookup, observable metamethods, callback
//! reentrancy, caller/security contexts (including World of Warcraft
//! `FrameScript` restrictions), combat-state secrecy, and fail-closed
//! validation of unknown mandatory metadata fields.

use flick_backend::{Diagnostic, Span as WireSpan};

use crate::refusal;

/// Mandatory host observation names recognized by `flick/lua`.
/// Any other required observation fails closed instead of being silently dropped.
pub const KNOWN_REQUIRED_OBSERVATIONS: &[&str] = &[
    "dynamic_lookup",
    "snapshot_lookup",
    "observable_metamethods",
    "caller_context",
    "intrinsic_caller_site",
    "error_taint_barrier",
    "runtime_combat_check",
    "reentrant_callback",
    "secret_result",
    "secret_sink",
];

/// Profile and version provenance retained by imported host metadata,
/// written as `<profile>@<version>` or `<profile>@<version> sha256:<hex>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileProvenance {
    pub profile: String,
    pub version: String,
    pub fingerprint: Option<String>,
}

impl ProfileProvenance {
    /// Parses `"<profile>@<version>"` or `"<profile>@<version> sha256:<hex>"`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let mut parts = trimmed.split_whitespace();
        let Some(head) = parts.next() else {
            return Err("empty provenance string; expected `<profile>@<version>`".into());
        };
        let Some((profile, version)) = head.split_once('@') else {
            return Err(format!(
                "invalid provenance `{trimmed}`: expected `<profile>@<version>`"
            ));
        };
        if profile.is_empty() || version.is_empty() {
            return Err(format!(
                "invalid provenance `{trimmed}`: profile and version must both be non-empty"
            ));
        }
        let fingerprint = match (parts.next(), parts.next()) {
            (None, _) => None,
            (Some(fp), None) if fp.starts_with("sha256:") && fp.len() > "sha256:".len() => {
                Some(fp.to_owned())
            }
            (Some(other), _) => {
                return Err(format!(
                    "invalid provenance fingerprint `{other}` in `{trimmed}`; expected `sha256:<hex>`"
                ));
            }
        };
        Ok(Self {
            profile: profile.to_owned(),
            version: version.to_owned(),
            fingerprint,
        })
    }

    /// Canonical string representation matching `reviewed` / `provenance`.
    pub fn format(&self) -> String {
        match &self.fingerprint {
            Some(fp) => format!("{}@{} {fp}", self.profile, self.version),
            None => format!("{}@{}", self.profile, self.version),
        }
    }

    /// Whether this provenance matches an active host profile (`id` or `platform`)
    /// and its pinned full/short version.
    pub fn matches_host(&self, id: &str, platform: &str, build: &str, short_version: &str) -> bool {
        let profile_ok = self.profile == id
            || self.profile == platform
            || self.profile == format!("lua/{platform}");
        let version_ok = self.version == build || self.version == short_version;
        profile_ok && version_ok
    }
}

/// How a host global path is resolved on each call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LookupMode {
    /// Conservative default: look up the host global on every call.
    #[default]
    Dynamic,
    /// Snapshot the host global at chunk load time.
    Snapshot,
    /// Immutable after load; release lowering may capture a local alias.
    Stable,
}

/// Whether metamethods (`__index`, `__eq`, `__call`, ...) are observable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MetamethodMode {
    #[default]
    Observable,
    None,
}

/// Whether host callbacks may re-enter Flick during execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReentrancyMode {
    #[default]
    Reentrant,
    None,
}

/// Caller/security context sensitivity (e.g., `FrameScript` APIs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CallerContext {
    #[default]
    Normal,
    /// Observes caller frame / taint / error barrier; must not be wrapped or inlined across.
    Sensitive,
    /// Requires direct intrinsic call-site emission; wrappers are observable and refused.
    Intrinsic,
    /// Restricted secure snippet target; ordinary Flick code is explicitly refused.
    RestrictedSnippet,
}

/// Combat lockdown / taint policy on restricted hosts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CombatPolicy {
    #[default]
    None,
    /// Runtime combat/taint guard; must never be hoisted, cached, or elided.
    RuntimeCheck,
    /// Protected action subject to runtime combat lockdown/taint checks.
    Protected,
    /// Invalid static capability claiming to bypass runtime combat/taint checks.
    StaticCapability,
}

/// Reviewed host-binding observations carried by imported API metadata.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "used by API import validation tests")
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingObservations {
    pub lookup: LookupMode,
    pub metamethod: MetamethodMode,
    pub reentrancy: ReentrancyMode,
    pub suspends: bool,
    pub caller: CallerContext,
    pub combat: CombatPolicy,
    pub secret_result: bool,
    pub secret_sink: bool,
    pub secret_args: Vec<usize>,
    /// Mandatory observation requirements; unknown entries fail closed.
    pub required_metadata: Vec<String>,
}

/// An imported host binding record retaining profile/version provenance and
/// reviewed observations (e.g., from Lua/WoW API documentation imports).
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "used by API import validation tests")
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedBinding {
    pub name: String,
    pub host_symbol: String,
    pub provenance: ProfileProvenance,
    pub observations: BindingObservations,
}

impl ImportedBinding {
    /// Emits the Flick metadata lines for this imported binding, preserving
    /// profile/version provenance and every reviewed observation.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "used by API import validation tests")
    )]
    pub fn render_metadata_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(format!("provenance \"{}\"", self.provenance.format()));
        if self.provenance.fingerprint.is_some() {
            lines.push(format!("reviewed \"{}\"", self.provenance.format()));
        }
        match self.observations.lookup {
            LookupMode::Dynamic => {}
            LookupMode::Snapshot => lines.push("lookup snapshot".into()),
            LookupMode::Stable => lines.push("lookup stable".into()),
        }
        if self.observations.metamethod == MetamethodMode::None {
            lines.push("metamethod raw".into());
        }
        if self.observations.reentrancy == ReentrancyMode::None {
            lines.push("reentrancy non_reentrant".into());
        }
        match self.observations.caller {
            CallerContext::Normal => {}
            CallerContext::Sensitive => lines.push("caller sensitive".into()),
            CallerContext::Intrinsic => lines.push("caller intrinsic".into()),
            CallerContext::RestrictedSnippet => lines.push("caller restricted_snippet".into()),
        }
        match self.observations.combat {
            CombatPolicy::None => {}
            CombatPolicy::RuntimeCheck => lines.push("combat runtime_check".into()),
            CombatPolicy::Protected => lines.push("combat protected".into()),
            CombatPolicy::StaticCapability => lines.push("combat static_capability".into()),
        }
        if self.observations.secret_result {
            lines.push("secret_result".into());
        }
        if self.observations.secret_sink {
            lines.push("secret_sink".into());
        }
        for arg in &self.observations.secret_args {
            lines.push(format!("secret_arg {arg}"));
        }
        for req in &self.observations.required_metadata {
            lines.push(format!("requires \"{req}\""));
        }
        lines
    }
}

/// Validates an imported binding's provenance and observations against an
/// active host profile, failing closed on restricted snippets, stale combat
/// capabilities, stale/mismatched provenance, and unknown required metadata.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "used by API import validation tests")
)]
pub fn validate_imported_binding(
    binding: &ImportedBinding,
    active_profile_id: &str,
    active_platform: &str,
    active_build: &str,
    active_short_version: &str,
    span: Option<WireSpan>,
) -> Vec<Diagnostic> {
    let mut errors = Vec::new();
    if !binding.provenance.matches_host(
        active_profile_id,
        active_platform,
        active_build,
        active_short_version,
    ) {
        errors.push(refusal(
            format!(
                "stale or mismatched provenance `{}` on `{}`: active profile is `{active_profile_id}@{active_build}`",
                binding.provenance.format(),
                binding.name
            ),
            span,
            vec![],
        ));
    }
    if binding.observations.caller == CallerContext::RestrictedSnippet {
        errors.push(refusal(
            format!(
                "`{}` targets a restricted secure snippet (`caller restricted_snippet`): ordinary Flick code cannot be emitted as a WoW restricted snippet",
                binding.name
            ),
            span,
            vec![],
        ));
    }
    if binding.observations.combat == CombatPolicy::StaticCapability {
        errors.push(refusal(
            format!(
                "`{}` declares a static combat capability (`combat static_capability`): static capabilities can become stale and never bypass runtime combat/taint checks",
                binding.name
            ),
            span,
            vec![],
        ));
    }
    for req in &binding.observations.required_metadata {
        if !KNOWN_REQUIRED_OBSERVATIONS.contains(&req.as_str()) {
            errors.push(refusal(
                format!(
                    "unknown required foreign metadata `{req}` on `{}`: mandatory observations fail closed when unsupported",
                    binding.name
                ),
                span,
                vec![],
            ));
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_parses_and_matches_profile_versions() {
        let prov = ProfileProvenance::parse("wow-retail@12.1.5.70961 sha256:abc123")
            .expect("provenance parses");
        assert_eq!(prov.profile, "wow-retail");
        assert_eq!(prov.version, "12.1.5.70961");
        assert_eq!(prov.fingerprint.as_deref(), Some("sha256:abc123"));
        assert_eq!(prov.format(), "wow-retail@12.1.5.70961 sha256:abc123");
        assert!(prov.matches_host("wow-retail", "wow-retail", "12.1.5.70961", "12.1.5"));
        assert!(!prov.matches_host("wow-forever", "wow-forever", "1.60.1.71037", "1.60.1"));
        assert!(!prov.matches_host("wow-retail", "wow-retail", "12.2.0.80000", "12.2.0"));
        assert!(ProfileProvenance::parse("bad-no-at").is_err());
        assert!(ProfileProvenance::parse("wow-retail@12.1.5 md5:bad").is_err());
    }

    #[test]
    fn imported_binding_retains_provenance_and_rejects_forbidden_cases() {
        let span = Some(WireSpan {
            file: 0,
            start: 0,
            end: 10,
        });
        let valid = ImportedBinding {
            name: "unit_health".into(),
            host_symbol: "UnitHealth".into(),
            provenance: ProfileProvenance::parse("wow-retail@12.1.5.70961 sha256:deadbeef")
                .expect("valid"),
            observations: BindingObservations {
                secret_result: true,
                combat: CombatPolicy::RuntimeCheck,
                required_metadata: vec!["secret_result".into(), "runtime_combat_check".into()],
                ..BindingObservations::default()
            },
        };
        assert!(
            validate_imported_binding(
                &valid,
                "wow-retail",
                "wow-retail",
                "12.1.5.70961",
                "12.1.5",
                span
            )
            .is_empty()
        );
        let rendered = valid.render_metadata_lines();
        assert!(
            rendered.contains(&"provenance \"wow-retail@12.1.5.70961 sha256:deadbeef\"".into())
        );
        assert!(rendered.contains(&"reviewed \"wow-retail@12.1.5.70961 sha256:deadbeef\"".into()));
        assert!(rendered.contains(&"secret_result".into()));

        let bad = ImportedBinding {
            name: "bad_snippet".into(),
            host_symbol: "SecureHandlerExecute".into(),
            provenance: ProfileProvenance::parse("wow-retail@11.0.0").expect("old"),
            observations: BindingObservations {
                caller: CallerContext::RestrictedSnippet,
                combat: CombatPolicy::StaticCapability,
                required_metadata: vec!["unknown_future_guard".into()],
                ..BindingObservations::default()
            },
        };
        let errs = validate_imported_binding(
            &bad,
            "wow-retail",
            "wow-retail",
            "12.1.5.70961",
            "12.1.5",
            span,
        );
        assert_eq!(errs.len(), 4, "{errs:#?}");
    }
}

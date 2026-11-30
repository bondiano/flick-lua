//! Optional `flick:backend/session@0.1.0` implementation for live Lua REPL
//! sessions on stock Lua 5.1 (`lua51`) and `LuaJIT` 2.1 (`luajit`).

mod check;
mod emit_phrase;
mod rewrite;
#[cfg(test)]
mod tests;

use flick_backend::session::{
    BackendSession, PhraseOutput, PhraseRequest, SessionCapability, SessionConfig, SessionPlan,
};
use flick_backend::{ArtifactKind, Diagnostic, OptionValue};

use crate::profiles::{self, DIALECTS, Dialect};
use crate::{Lua, emit, refusal};

const CBOR_DRIVER: &str = include_str!("../../session/cbor.lua");
const VALUE_DRIVER: &str = include_str!("../../session/value.lua");
const SOURCEMAP_DRIVER: &str = include_str!("../../session/sourcemap.lua");
const RUNNER_DRIVER: &str = include_str!("../../session/runner.lua");

const RUNNER_PATH: &str = "_flick/repl-runner.lua";

impl BackendSession for Lua {
    fn session_capability(&self) -> SessionCapability {
        SessionCapability::Live
    }

    fn session_open(&self, config: &SessionConfig) -> Result<SessionPlan, Vec<Diagnostic>> {
        let dialect = select_dialect(&config.tags, &config.options)?;
        let command = if dialect.tag == "luajit" {
            option_str(&config.options, "session.luajit")
                .or_else(|| option_str(&config.options, "session.lua"))
                .unwrap_or("luajit")
        } else {
            option_str(&config.options, "session.lua").unwrap_or("lua")
        }
        .to_owned();

        let mut args = vec![RUNNER_PATH.to_owned()];
        if let Some(version) = option_str(&config.options, "session.runner_protocol_version") {
            args.push("--protocol-version".to_owned());
            args.push(version.to_owned());
        }

        let mut bootstrap = Vec::with_capacity(emit::KERNEL_CHUNKS.len() + 4);
        for &(name, text) in emit::KERNEL_CHUNKS {
            bootstrap.push(emit::artifact(
                emit::kernel_path(name),
                ArtifactKind::Source,
                text.to_owned(),
            ));
        }
        bootstrap.push(emit::artifact(
            "_flick/repl-cbor.lua".to_owned(),
            ArtifactKind::Source,
            CBOR_DRIVER.to_owned(),
        ));
        bootstrap.push(emit::artifact(
            "_flick/repl-value.lua".to_owned(),
            ArtifactKind::Source,
            VALUE_DRIVER.to_owned(),
        ));
        bootstrap.push(emit::artifact(
            "_flick/repl-sourcemap.lua".to_owned(),
            ArtifactKind::Source,
            SOURCEMAP_DRIVER.to_owned(),
        ));
        bootstrap.push(emit::artifact(
            RUNNER_PATH.to_owned(),
            ArtifactKind::Source,
            RUNNER_DRIVER.to_owned(),
        ));

        Ok(SessionPlan {
            command,
            args,
            env: Vec::new(),
            protocol_version: config.protocol_version,
            bootstrap,
        })
    }

    fn session_emit_phrase(
        &self,
        request: &PhraseRequest,
    ) -> Result<PhraseOutput, Vec<Diagnostic>> {
        emit_phrase::emit_phrase(request)
    }
}

pub(super) fn option_str<'a>(options: &'a [OptionValue], key: &str) -> Option<&'a str> {
    options
        .iter()
        .find(|o| o.key == key)
        .map(|o| o.value.as_str())
}

pub(super) fn select_dialect(
    tags: &[String],
    options: &[OptionValue],
) -> Result<&'static Dialect, Vec<Diagnostic>> {
    if let Some(raw) = option_str(options, "dialect") {
        if let Some(found) = DIALECTS.iter().find(|d| d.tag == raw) {
            return Ok(found);
        }
        let known: Vec<&str> = DIALECTS.iter().map(|d| d.tag).collect();
        return Err(vec![refusal(
            format!(
                "unknown Lua dialect `{raw}`; supported dialects are {}",
                known.join(", ")
            ),
            None,
            vec![],
        )]);
    }
    Ok(profiles::dialect(tags))
}

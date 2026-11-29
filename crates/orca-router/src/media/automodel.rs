//! A media request's model name, when the router does not have it (ROUTER.md "Unknown media
//! models are auto").
//!
//! On the media routes (images, speech, transcriptions, music) a `model` that the router has no
//! model of that kind for, or the literal `auto`, means "the router picks as usual": the request
//! is placed as if it named no model. The answer says so in `x-abhoth-model: auto(<requested>)`
//! and the request log records `model_auto`. A pin stays strict: `<unknown>@<server>` is a 400,
//! while `auto@<server>` lets the router pick the model on that server. Chat routes are not
//! touched by this.

use std::sync::{Arc, Mutex};

use crate::control::schema::{ControlConfig, ModelKind};

pub const HEADER: &str = "x-abhoth-model";

/// The longest requested name echoed back.
const MAX_ECHO: usize = 80;

tokio::task_local! {
    /// The name the current media request asked for, when it became `auto` (set by
    /// `media::handle`).
    pub static AUTO: Arc<Mutex<Option<String>>>;
}

pub fn is_auto(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("auto")
}

/// Does the router have `name` for one of `kinds`: a whole model (not a component) by id or
/// alias, or an engine that lists one of the kinds (or its served id)?
pub fn known(c: &ControlConfig, kinds: &[ModelKind], name: &str) -> bool {
    let n = name.trim();
    let model = c.models.iter().any(|(id, m)| {
        m.kind.is_some_and(|k| kinds.contains(&k))
            && m.role.is_none()
            && (id.eq_ignore_ascii_case(n) || m.aliases.iter().any(|a| a.eq_ignore_ascii_case(n)))
    });
    if model {
        return true;
    }
    let listed = |engine: &str| {
        c.cards.values().any(|card| {
            card.engines.as_ref().is_some_and(|map| {
                kinds.iter().any(|k| {
                    map.get(k.as_str())
                        .is_some_and(|v| v.iter().any(|e| e == engine))
                })
            })
        })
    };
    c.engines.iter().any(|(id, e)| {
        (id.eq_ignore_ascii_case(n) || (!e.served_id.is_empty() && e.served_id == n)) && listed(id)
    })
}

/// Record that the current request's model became `auto`.
pub fn note(requested: &str) {
    let clean: String = requested
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .filter(|c| !matches!(c, '(' | ')'))
        .take(MAX_ECHO)
        .collect();
    let _ = AUTO.try_with(|a| *a.lock().unwrap() = Some(clean));
}

/// The value for [`HEADER`], when the current request's model became `auto`.
pub fn outcome(a: &Mutex<Option<String>>) -> Option<String> {
    a.lock().unwrap().as_ref().map(|r| format!("auto({r})"))
}

/// The current request's requested name, when it became `auto` (for the request log).
pub fn current() -> Option<String> {
    AUTO.try_with(|a| a.lock().unwrap().clone()).ok().flatten()
}

/// The model to place by: `Ok(Some(name))` for one the router has, `Ok(None)` to pick as usual
/// (none asked for, `auto`, or unknown and not pinned; the last two are noted), `Err` for an
/// unknown model pinned to a server.
pub fn pick(
    c: &ControlConfig,
    kinds: &[ModelKind],
    model: Option<&str>,
    pinned: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if is_auto(m) {
        note(m);
        return Ok(None);
    }
    if known(c, kinds, m) {
        return Ok(Some(m.to_string()));
    }
    if let Some(s) = pinned {
        return Err(format!(
            "unknown model '{m}' for {}: a pinned '{m}@{s}' must name a model the router has \
             (use 'auto@{s}' to let it pick)",
            kinds
                .iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join("/")
        ));
    }
    tracing::info!("media: model {m} is not one the router has: auto");
    note(m);
    Ok(None)
}

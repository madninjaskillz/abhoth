//! `GET /v1/abhoth/plan?model=X` (0.16.93; docs/design/ENGINES-UI-REWORK.md 3.1, 3.3): what
//! asking for model `X` would do now, for the caller, before it asks. The chat's model picker
//! shows it on a "Switch a card" row:
//!
//! - the card the load would take and what unloads there; the cards that keep serving;
//! - how many replies are running on the card it takes (a count, never whose);
//! - whether this caller may load it, and what would hold it up now;
//! - the order (card by card, or all at once and why) and a time learned from past loads.
//!
//! The same switch [`crate::switch::ondemand_switch::OnDemandSwitcher::ask`] would run, filtered
//! like the user view: no URLs, keys, lease holders or other callers. Read-only: it never
//! loads, switches or drains anything.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use axum::http::HeaderMap;
use axum::response::Response;
use orca_core::router_mode::LoadEstimate;
use serde::{Deserialize, Serialize};

use crate::access::{AuthError, Perm, Principal};
use crate::config::Snapshot;
use crate::control_api::model::RouteView;
use crate::proxy::json_response;
use crate::state::AppState;
use crate::switch::{CardSpec, Estimate};

/// A card and the model on it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardModel {
    pub card: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `GET /v1/abhoth/plan?model=X`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPlan {
    /// The name asked about, as the router lists it.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `live`, `cold` or `switching`.
    pub status: String,
    /// A message for it would be served now (live), or the router would load it for this
    /// caller (it may still wait: `waits`).
    pub allowed: bool,
    /// Why not, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_not: Option<String>,
    /// The card it would take (the router picks it when the message comes: a preview).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    /// Live: the cards serving it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub serving: Vec<String>,
    /// What unloads, card by card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unloads: Vec<CardModel>,
    /// The cards that keep serving what they run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keeps_serving: Vec<CardModel>,
    /// The cards that restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restarts: Vec<String>,
    /// Replies running now on the cards that restart (they finish first). A count only.
    pub mid_reply: u32,
    /// What would hold it up now (a guard, another switch, a held card, replies running).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<String>,
    /// The restart order: one card at a time, or all in one wave.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<Vec<String>>,
    /// Why the cards restart together, when more than one restarts at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub together: Option<String>,
    /// How long it should take: a guess learned from past loads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<LoadEstimate>,
    /// The estimate in words ("usually 40–50 s (last 2 loads)").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_text: Option<String>,
    /// Once loaded, it stays at least this long (the on-demand minimum stay).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub min_stay_seconds: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The wire shape of an estimate.
pub fn wire(e: &Estimate) -> LoadEstimate {
    LoadEstimate {
        seconds: e.seconds,
        low: e.low,
        high: e.high,
        samples: e.samples,
        source: e.source.clone(),
        staggered: e.staggered,
    }
}

/// "45 s", "1 min 49 s", "2 min".
pub fn secs_text(s: u64) -> String {
    if s < 90 {
        format!("{s} s")
    } else if s.is_multiple_of(60) {
        format!("{} min", s / 60)
    } else {
        format!("{} min {} s", s / 60, s % 60)
    }
}

/// An estimate in words, always as a guess: "usually 40–50 s (last 2 loads)", "about 45 s (1
/// load timed)", "about 1 min 30 s (a guess: no load of it timed yet)".
pub fn estimate_text(e: &LoadEstimate) -> String {
    let range = if e.low + 2 < e.high {
        if e.high < 90 {
            format!("{}–{} s", e.low, e.high)
        } else {
            format!("{} – {}", secs_text(e.low), secs_text(e.high))
        }
    } else {
        secs_text(e.seconds)
    };
    let card_by_card = if e.staggered { ", card by card" } else { "" };
    match e.source.as_str() {
        "history" if e.samples >= 2 => {
            format!("usually {range} (last {} loads{card_by_card})", e.samples)
        }
        "history" => format!("about {range} (1 load timed{card_by_card})"),
        "similar" => format!("about {range} (timed on another card{card_by_card})"),
        "engine" => format!("about {range} (from other models on this engine{card_by_card})"),
        _ => format!(
            "about {} (a guess: no load of it timed yet{card_by_card})",
            secs_text(e.seconds)
        ),
    }
}

/// Catalog model id -> its title, from the routes.
fn titles(routes: &[RouteView]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for r in routes {
        if let (Some(m), Some(t)) = (&r.model, &r.title) {
            out.entry(m.clone()).or_insert_with(|| t.clone());
        }
    }
    out
}

/// What the row's estimate is: the switch a request for `target` would run on `card` now.
pub fn load_estimate(
    st: &AppState,
    snap: &Snapshot,
    target: &str,
    card: &str,
) -> Option<LoadEstimate> {
    let sw = st.ext.ondemand.switcher.get()?;
    let od = &snap.config.on_demand;
    let md = od.models.get(target)?.for_card(card);
    let p = sw.preview(
        target,
        card,
        &md,
        &crate::guards::Caller::default(),
        od.allow_both_cards,
    )?;
    (!p.already && p.refused.is_none()).then(|| wire(&p.estimate))
}

fn err(status: u16, message: &str) -> Response {
    json_response(
        status,
        &serde_json::json!({"error": {"message": message, "type": "invalid_request_error"}}),
    )
}

/// The `model` of a query string.
fn model_param(query: Option<&str>) -> Option<String> {
    crate::admin_sso::query_param(query, "model").map(|m| m.trim().to_string())
}

/// The plan for `p` (the handler's body; tests call it directly).
pub async fn plan_for(
    st: &AppState,
    p: &Principal,
    caller: crate::guards::Caller,
    name: &str,
) -> Result<UserPlan, (u16, String)> {
    let Some(cp) = st.control.get() else {
        return Err((
            404,
            "this router has no control plane: no switch preview".into(),
        ));
    };
    if !cp.access.allows(p, Perm::Models) {
        return Err((403, "this caller may not list models".into()));
    }
    let snap = st.snapshot();
    let routes = cp.backend.routes();
    let visible = |r: &&RouteView| (p.is_admin() || !r.hidden) && p.may_use_route(&r.access);
    // the name, or a name it renames (an engine's served id)
    let route = routes
        .iter()
        .filter(visible)
        .find(|r| r.name.eq_ignore_ascii_case(name))
        .or_else(|| {
            crate::discovery::alias_targets(&routes)
                .into_iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(name))
                .and_then(|(_, t)| routes.iter().filter(visible).find(|r| r.name == t))
        })
        .ok_or((404, format!("no model {name} for this caller")))?;
    let mut titles = titles(&routes);
    for c in cp.backend.chat_cards() {
        if let (Some(m), Some(t)) = (c.model, c.model_title) {
            titles.entry(m).or_insert(t);
        }
    }
    let title_of = |m: &str| titles.get(m).cloned();
    let mut out = UserPlan {
        model: route.name.clone(),
        title: route.title.clone(),
        status: "cold".into(),
        ..UserPlan::default()
    };
    let serving = crate::discovery::serving_cards(&snap, route);
    if !serving.is_empty() || !route.serving_now.is_empty() {
        out.status = "live".into();
        out.allowed = true;
        out.serving = if serving.is_empty() {
            crate::control_api::user_view::card_letters(&route.serving_now)
        } else {
            serving
        };
        out.card = out.serving.first().cloned();
        return Ok(out);
    }
    if cp.backend.state().job.is_some() && route.cold == "on_demand" {
        out.status = "switching".into();
    }
    let no = |mut out: UserPlan, why: &str| {
        out.allowed = false;
        out.why_not = Some(why.to_string());
        Ok(out)
    };
    match route.cold.as_str() {
        "reject" => {
            return no(
                out,
                "Not loaded, and the router doesn't load it on request.",
            );
        }
        "fallback" => return no(out, "Not loaded: a loaded model answers instead."),
        _ => {}
    }
    if !cp.access.allows(p, Perm::OnDemand) {
        return no(
            out,
            "This key may not load models on request; a loaded model can be used.",
        );
    }
    let card = match crate::ondemand::preview(st, &snap, &route.name) {
        Ok(c) if !c.is_empty() => c,
        Ok(_) => return no(out, "No card can run it now."),
        Err(why) => return no(out, &why),
    };
    let od = &snap.config.on_demand;
    out.card = Some(card.clone());
    out.min_stay_seconds = od.min_stay_seconds;
    out.allowed = true;
    let Some(sw) = st.ext.ondemand.switcher.get() else {
        // the profiles API switches (no orchestrator here): the card and what it runs only
        if let Some(m) = snap
            .config
            .upstreams
            .get(&card)
            .and_then(|u| u.catalog_model.clone())
        {
            out.unloads.push(CardModel {
                card: card.clone(),
                title: title_of(&m),
                model: m,
            });
        }
        return Ok(out);
    };
    let md = od.models[&route.name].for_card(&card);
    let Some(pv) = sw.preview(&route.name, &card, &md, &caller, od.allow_both_cards) else {
        return no(out, "No engine profile here can run it on that card.");
    };
    let off = CardSpec::off();
    let on = |c: &str, s: &crate::switch::Spec| s.get(c).cloned().unwrap_or_else(|| off.clone());
    for c in &pv.moving {
        let was = on(c, &pv.now);
        if !was.is_off() && on(c, &pv.to) != was {
            out.unloads.push(CardModel {
                card: c.clone(),
                title: title_of(&was.model),
                model: was.model.clone(),
            });
        }
    }
    let up = |c: &str| snap.config.upstreams.get(c).is_some_and(|u| u.online);
    for (c, s) in &pv.now {
        if !s.is_off() && !pv.moving.contains(c) && up(c) {
            out.keeps_serving.push(CardModel {
                card: c.clone(),
                title: title_of(&s.model),
                model: s.model.clone(),
            });
        }
    }
    out.restarts = pv.moving.clone();
    out.mid_reply = pv.moving.iter().map(|c| st.card(c).inflight).sum();
    out.order = pv.waves.waves.clone();
    out.together = pv.waves.together.clone();
    if pv.refused.is_some() {
        out.allowed = false;
        out.why_not = Some(format!(
            "Loading it restarts cards {}: only an admin switch does that (Switch all cards).",
            pv.moving.join(" and ")
        ));
        return Ok(out);
    }
    out.waits = pv.waits.clone();
    if out.mid_reply > 0 {
        out.waits.push(format!(
            "{} {} running on card {} finish{} first",
            out.mid_reply,
            if out.mid_reply == 1 {
                "reply"
            } else {
                "replies"
            },
            pv.moving.join(", "),
            if out.mid_reply == 1 { "es" } else { "" }
        ));
    }
    if !pv.already {
        let e = wire(&pv.estimate);
        out.estimate_text = Some(estimate_text(&e));
        out.estimate = Some(e);
    }
    Ok(out)
}

/// `GET /v1/abhoth/plan?model=X`.
pub async fn handle(
    st: &Arc<AppState>,
    query: Option<&str>,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
) -> Response {
    let Some(cp) = st.control.get() else {
        return err(404, "this router has no control plane: no switch preview");
    };
    let p = match cp
        .access
        .authenticate(headers, peer, "GET", orca_core::router_mode::PLAN_PATH)
        .await
    {
        Ok(p) => p,
        Err(AuthError::Unauthorized(m)) => return err(401, m),
        Err(AuthError::Unavailable) => {
            return err(
                503,
                "the accounts server can't vouch for this key right now",
            );
        }
    };
    if !cp.access.allows(&p, Perm::Models) {
        return err(
            if matches!(p, Principal::Anonymous { .. }) {
                401
            } else {
                403
            },
            "this caller may not list models (an Abhoth API key is needed)",
        );
    }
    let Some(model) = model_param(query).filter(|m| !m.is_empty() && m.len() <= 200) else {
        return err(400, "say which model: ?model=<name>");
    };
    let caller = crate::switch::gate::chat_caller(st, headers, peer).await;
    match plan_for(st, &p, caller, &model).await {
        Ok(plan) => json_response(200, &serde_json::to_value(plan).unwrap_or_default()),
        Err((status, m)) => err(status, &m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn est(low: u64, high: u64, samples: u32, source: &str) -> LoadEstimate {
        LoadEstimate {
            seconds: (low + high) / 2,
            low,
            high,
            samples,
            source: source.into(),
            staggered: false,
        }
    }

    #[test]
    fn estimates_read_as_a_guess_with_where_they_come_from() {
        assert_eq!(
            estimate_text(&est(40, 50, 2, "history")),
            "usually 40–50 s (last 2 loads)"
        );
        assert_eq!(
            estimate_text(&est(42, 42, 1, "history")),
            "about 42 s (1 load timed)"
        );
        assert_eq!(
            estimate_text(&est(90, 90, 0, "config")),
            "about 1 min 30 s (a guess: no load of it timed yet)"
        );
        let mut e = est(180, 210, 3, "history");
        e.staggered = true;
        assert_eq!(
            estimate_text(&e),
            "usually 3 min – 3 min 30 s (last 3 loads, card by card)"
        );
        assert_eq!(secs_text(109), "1 min 49 s");
    }

    #[test]
    fn the_model_comes_from_the_query() {
        assert_eq!(
            model_param(Some("x=1&model=inkling2-mini")).as_deref(),
            Some("inkling2-mini")
        );
        assert_eq!(
            model_param(Some("model=Qwen4%2035B")).as_deref(),
            Some("Qwen4 35B")
        );
        assert_eq!(model_param(None), None);
    }

    use crate::guards::Caller;
    use crate::switch::fake::{FakeHost, FakePlane};
    use crate::switch::ondemand_switch::InProcess;
    use crate::switch::{LoadHistory, Orchestrator, Spec, SwitchConfig};

    fn dense() -> CardSpec {
        CardSpec::new("ninfer", "4lane", "dense", 4)
    }

    /// The discovery rig (dense on A and B, two replies on A, `small-model` loadable), with
    /// the in-process switcher over a fake host, and two more routes: one hidden, one for
    /// admins only.
    fn rig(
        history: Option<Arc<dyn LoadHistory>>,
    ) -> (
        tempfile::TempDir,
        Arc<AppState>,
        Vec<crate::state::CardGuard>,
    ) {
        let (d, st, replies) = crate::discovery::tests::router_with_cards();
        let main = d.path().join("router.toml");
        let mut text = std::fs::read_to_string(&main).unwrap();
        text.push_str(
            &"\n[routes.secret-model]\ntargets = [{ model = \"small\" }]\ncold = \"on_demand\"\nhidden = true\nOD\
             \n[routes.admin-model]\ntargets = [{ model = \"small\" }]\ncold = \"on_demand\"\naccess = \"admins\"\nOD"
                .replace(
                    "OD",
                    "on_demand = { pick = { engine = \"ninfer\", profile = \"2lane\" }, cards = [\"A\", \"B\"] }\n",
                ),
        );
        std::fs::write(&main, text).unwrap();
        st.control.get().unwrap().backend.reload_from_disk();
        let mut now = Spec::new();
        now.insert("A".into(), dense());
        now.insert("B".into(), dense());
        let orch = Arc::new(Orchestrator::new(
            SwitchConfig::deepthought_like(&["A", "B"]),
            FakeHost::with(now.clone()),
            FakePlane::new(crate::leases::SlotView::default()),
            Arc::new(crate::switch::MemJobSink::default()),
        ));
        if let Some(h) = history {
            orch.set_history(h);
        }
        let pick: crate::switch::ondemand_switch::PickSpec =
            Arc::new(|m| Some(CardSpec::new(&m.engine, &m.engine_profile, &m.model, 2)));
        let sw = InProcess::new(orch, pick, Some("dense-x2".into()), now);
        st.ext.ondemand.switcher.set(Arc::new(sw)).ok();
        (d, st, replies)
    }

    struct Two;
    impl LoadHistory for Two {
        fn recent(&self, card: &str, spec: &CardSpec, _n: usize) -> Vec<f64> {
            if card == "B" && spec.model == "small" {
                vec![41.7, 45.0]
            } else {
                vec![]
            }
        }
    }

    const LAN: Principal = Principal::Anonymous { lan: true };

    #[tokio::test]
    async fn the_plan_says_which_card_what_unloads_and_how_long() {
        let (_d, st, _r) = rig(None);
        let p = plan_for(&st, &LAN, Caller::default(), "small-model")
            .await
            .unwrap();
        assert_eq!(p.status, "cold");
        assert!(p.allowed, "{p:?}");
        assert_eq!(p.title.as_deref(), Some("Small model"));
        // B: idle longest (A has two replies running); A keeps serving
        assert_eq!(p.card.as_deref(), Some("B"));
        assert_eq!(p.restarts, ["B"]);
        assert_eq!(
            p.unloads,
            [CardModel {
                card: "B".into(),
                model: "dense".into(),
                title: Some("Dense 27B".into())
            }]
        );
        assert_eq!(p.keeps_serving.len(), 1);
        assert_eq!(p.keeps_serving[0].card, "A");
        assert_eq!(p.mid_reply, 0);
        assert!(p.waits.is_empty(), "{:?}", p.waits);
        assert_eq!(p.order, [["B"]]);
        // nothing timed yet: the config's guess, said as one
        let e = p.estimate.unwrap();
        assert_eq!((e.seconds, e.source.as_str()), (90, "config"));
        assert_eq!(
            p.estimate_text.as_deref(),
            Some("about 1 min 30 s (a guess: no load of it timed yet)")
        );
        // a live model needs nothing
        let live = plan_for(&st, &LAN, Caller::default(), "dense-27b")
            .await
            .unwrap();
        assert_eq!(live.status, "live");
        assert!(live.allowed);
        assert_eq!(live.serving, ["A", "B"]);
        assert!(live.estimate.is_none() && live.unloads.is_empty());
    }

    #[tokio::test]
    async fn the_estimate_is_learned_from_past_loads() {
        let (_d, st, _r) = rig(Some(Arc::new(Two)));
        let p = plan_for(&st, &LAN, Caller::default(), "small-model")
            .await
            .unwrap();
        let e = p.estimate.unwrap();
        assert_eq!((e.low, e.high, e.samples), (46, 50, 2));
        assert_eq!(
            p.estimate_text.as_deref(),
            Some("usually 46–50 s (last 2 loads)")
        );
        // the model list's row carries the same estimate
        let m = crate::discovery::models_for(&st, Some(&LAN));
        let small = m.models.iter().find(|x| x.id == "small-model").unwrap();
        assert_eq!(small.load_estimate.as_ref(), Some(&e));
    }

    #[tokio::test]
    async fn replies_running_on_the_card_are_counted_never_named() {
        let (_d, st, _r) = rig(None);
        // only card B may run it (the router's placement), and a reply is running there
        let mut rc = st.snapshot().config.clone();
        rc.on_demand
            .models
            .get_mut("small-model")
            .unwrap()
            .per_card
            .insert(
                "B".into(),
                crate::config::CardPick {
                    engine: "ninfer".into(),
                    engine_profile: "2lane".into(),
                    rank: 0,
                },
            );
        st.swap(crate::config::Snapshot::build(rc, None).unwrap());
        let _b = st.begin("B");
        let p = plan_for(&st, &LAN, Caller::default(), "small-model")
            .await
            .unwrap();
        let card = p.card.clone().unwrap();
        assert_eq!(p.mid_reply, st.card(&card).inflight);
        assert!(p.mid_reply > 0);
        assert!(
            p.waits.iter().any(|w| w.contains("finish")),
            "{:?}",
            p.waits
        );
        let json = serde_json::to_string(&p).unwrap();
        assert!(
            !json.contains("http") && !json.contains("anonymous"),
            "{json}"
        );
    }

    #[tokio::test]
    async fn the_plan_is_filtered_like_the_user_view() {
        let (_d, st, _r) = rig(None);
        // hidden and admin-only models don't exist for a user
        for name in ["secret-model", "admin-model", "no-such-model"] {
            let e = plan_for(&st, &LAN, Caller::default(), name)
                .await
                .unwrap_err();
            assert_eq!(e.0, 404, "{name}: {e:?}");
        }
        // an admin sees them
        let p = plan_for(&st, &Principal::Loopback, Caller::default(), "admin-model").await;
        assert_eq!(p.unwrap().model, "admin-model");
        // a caller off the LAN without a key may not list models at all
        let e = plan_for(
            &st,
            &Principal::Anonymous { lan: false },
            Caller::default(),
            "small-model",
        )
        .await
        .unwrap_err();
        assert_eq!(e.0, 403);
    }
}

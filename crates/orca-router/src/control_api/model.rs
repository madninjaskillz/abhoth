//! The admin API's wire shapes (camelCase JSON), consumed by the Abhoth web UI's admin pages
//! and the supervisor dashboard. The control plane fills them from its own types; nothing here
//! carries a secret value (keys are references or absent).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// `GET /admin/api/state`: everything the Overview shows.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StateView {
    pub rev: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    pub mode: String,
    pub servers: Vec<ServerView>,
    pub guards: Vec<GuardView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<JobSummary>,
    pub layouts: Vec<LayoutView>,
    /// Unix milliseconds.
    pub updated: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerView {
    pub id: String,
    pub title: String,
    /// "ok" | "degraded" (SSH down) | "unknown".
    pub reachability: String,
    pub exec: String,
    pub active_layout: Option<String>,
    /// The active layout's definition differs from what runs (4.9).
    pub drift: bool,
    pub hostctl_ok: bool,
    pub cards: Vec<CardView>,
    /// This server is a VM the router manages (4.13), as last seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm: Option<VmView>,
}

/// A managed VM (`[servers.X.vm]`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VmView {
    pub id: u32,
    /// The server whose machine runs it.
    pub host: String,
    /// "running" | "stopped" | "unknown" (not asked yet, or the host did not answer).
    pub status: String,
    /// "manual" | "auto".
    pub lifecycle: String,
    pub stop_after_seconds: u64,
    /// The cards that live in it now.
    pub cards: Vec<String>,
    /// `auto`: when it will be stopped (ms), while no card lives in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stops_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Where a card lives (4.13).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CardResidence {
    /// The setting: "host", the VM's server id, or none (the router only follows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired: Option<String>,
    /// Where it is now: "host" or the VM's server id.
    pub observed: String,
    /// Where it can live: "host" and its VM's server id.
    pub options: Vec<String>,
    /// A move of this card is running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moving: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CardView {
    pub id: String,
    pub server: String,
    pub gpu_uuid: String,
    pub label: String,
    pub managed: bool,
    /// "online" | "offline" | "excluded" | "missing" | "discovered".
    pub admin_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admin_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<Telemetry>,
    pub lanes: u32,
    pub inflight: u32,
    pub queued: u32,
    pub leases: u32,
    pub on_demand: bool,
    /// Processes on this card that no layout owns.
    pub foreign: Vec<String>,
    /// D153: "gpu" or "cpu" (a CPU card has no GPU UUID, telemetry or layouts).
    #[serde(default = "gpu_word")]
    pub device: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_gib: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cores: Option<u32>,
    /// Drift (ROUTER-CONFIG.md 4.9): what changed in this card's definition since it started;
    /// a switch to the active layout (or the card offline and online) applies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift: Option<String>,
    /// Where the card lives, for a card that has a managed VM to live in (4.13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub residence: Option<CardResidence>,
}

fn gpu_word() -> String {
    "gpu".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EngineView {
    pub engine: String,
    /// The engine's display name (`[engines.<id>] title`), when it has one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub profile: String,
    pub model: String,
    pub served_id: String,
    /// The lifecycle state (5.1): off, preparing, starting, warming, ready, draining, stopping,
    /// failed, unknown.
    pub state: String,
    /// Unix milliseconds the state was entered.
    pub since: i64,
    pub healthy: bool,
}

/// One card's `nvidia-smi` sample (6.5).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Telemetry {
    pub name: String,
    pub mem_used_mib: u64,
    pub mem_total_mib: u64,
    pub util_pct: u32,
    pub temp_c: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mem_temp_c: Option<u32>,
    pub power_w: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_limit_w: Option<f64>,
    pub sm_mhz: u32,
    pub sm_max_mhz: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_clock_mhz: Option<u32>,
    /// Active clock-event reasons ("idle", "app_clocks", "sw_power_cap", ...).
    pub clock_reasons: Vec<String>,
    /// The clock check (6.6): "ok" | "warn: …".
    pub clock_check: String,
    pub age_ms: u64,
    pub stale: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GuardView {
    pub id: String,
    pub kind: String,
    pub active: bool,
    pub stale: bool,
    pub blocks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub retry_seconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LayoutView {
    pub id: String,
    pub title: String,
    pub server: String,
    pub mode: String,
    /// card -> "engine / profile / model", "off" or "same".
    pub cards: BTreeMap<String, String>,
    pub active: bool,
    /// "config" | "user" | "composed" | "on_demand".
    pub source: String,
}

/// `GET /admin/api/plan?server=&layout=` (5.3, 11.4).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub server: String,
    pub from: Option<String>,
    pub to: String,
    pub cards: Vec<PlanCard>,
    /// What happens to each role on each card (0.17.0, LAYOUTS-V2.md 3.1). The switch still
    /// runs card by card; this is the role-level view of the same plan.
    #[serde(default)]
    pub roles: Vec<PlanRole>,
    pub steps: Vec<PlanStep>,
    pub preconditions: Vec<Check>,
    pub blockers: Vec<Blocker>,
    pub restores: Vec<Restore>,
    pub drains: Vec<Drain>,
    pub routes: Vec<RouteChange>,
    pub slots_before: Vec<String>,
    pub slots_after: Vec<String>,
    pub estimate_seconds: u64,
    /// No blocker and every precondition passes.
    pub runnable: bool,
    /// "already live" etc.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanCard {
    pub card: String,
    pub before: String,
    pub after: String,
    /// keep | stop | start | restart
    pub action: String,
    pub reason: String,
}

/// One role of one card in a plan.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanRole {
    pub card: String,
    /// llm | image | tts | stt | music | embedding | video
    pub role: String,
    pub engine: String,
    /// `engine/profile/model` before and after, or `off`.
    pub before: String,
    pub after: String,
    /// keep | stop | start | restart
    pub action: String,
    /// Never switched (a kept role, or a standing engine on the card).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_gib: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// Its place in the card's start order (1 first) when it starts or restarts: engines that
    /// must see their room first, then capped roles largest first, then the one that can't
    /// be capped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlanStep {
    pub n: u32,
    pub title: String,
    pub detail: String,
    pub estimate_seconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub name: String,
    /// pass | fail | unknown
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    /// guard | lease | job | offline
    pub kind: String,
    pub id: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    pub retry_seconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Restore {
    pub file: String,
    pub bytes: u64,
    pub seconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Drain {
    pub card: String,
    pub inflight: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouteChange {
    pub route: String,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct JobSummary {
    pub id: String,
    pub server: String,
    pub kind: String,
    pub target: String,
    pub state: String,
    pub step: u32,
    pub steps: u32,
    pub title: String,
    pub started: i64,
    pub estimate_seconds: u64,
}

/// `GET /admin/api/jobs/{id}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub server: String,
    /// switch | offline | online | restart | reconcile
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub target: String,
    pub requested_by: String,
    /// queued | running | done | refused | rolled-back | failed | interrupted
    pub state: String,
    pub started: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub steps: Vec<JobStep>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct JobStep {
    pub n: u32,
    pub title: String,
    /// pending | running | ok | failed | skipped
    pub state: String,
    pub seconds: f64,
    /// Captured output (scrubbed of secrets), capped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuditRow {
    pub id: i64,
    pub time: i64,
    /// A principal label (never a key).
    pub who: String,
    pub action: String,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rev_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rev_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LeaseView {
    pub key: String,
    pub slot: String,
    pub card: String,
    /// main | agent | guard
    pub kind: String,
    pub holder: String,
    pub principal: String,
    pub expires_in_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LeasesView {
    pub frozen: bool,
    pub leases: Vec<LeaseView>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouteView {
    pub name: String,
    /// Targets in order, as text (`pool:live`, `card:A`, `model:x`, `upstream:u/model`,
    /// with " (fallback)").
    pub targets: Vec<String>,
    /// reject | fallback | on_demand
    pub cold: String,
    pub fallback: Vec<String>,
    pub access: String,
    pub adapters: Vec<String>,
    pub hidden: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_as: Option<String>,
    /// What would serve it now ("card A (ninfer)", "cold").
    pub serving_now: Vec<String>,
    pub allow_user_switch: bool,
    /// The catalog model its first `model` target names (D149 model metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// That catalog model's display name ("Qwen4 35B-A3B").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Image input from the config (catalog `vision` and the engine profile's options);
    /// `None` = can't be told without asking the engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
}

/// `PATCH /admin/api/routes/{name}`: only what the Routes page edits.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouteEdit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cold: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_user_switch: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDoc {
    pub rev: String,
    pub path: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One validation message (4.8), placed by TOML path and line.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub message: String,
    /// error | warning
    pub severity: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub ok: bool,
    pub problems: Vec<Problem>,
    /// Unified diff against the current file.
    pub diff: String,
    /// Routes affected, "active layout changed: apply" etc.
    pub consequences: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    /// The rev the text would have.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
}

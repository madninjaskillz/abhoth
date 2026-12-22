//! `--hostui` (headless): the web UI drives the agent loop (native or a bridge engine). Prints the URL and one line
//! per prompt and finished turn; Ctrl+C cancels a running turn, else stops the server.
//! Other projects opened in the browser get their own in-process session (C# starts a worker
//! process per project).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// `println!` that ignores a closed stdout: the host keeps serving when whoever started it stops
/// reading (a test harness, a closed terminal, a pipe), where `println!` would panic (D135).
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// `eprintln!` that ignores a closed stderr (see `say!`).
macro_rules! say_err {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

use anyhow::Result;
use orca_abstractions::ToolContext;
use orca_core::agent::AgentSession;
use orca_core::config::OrcaConfig;
use orca_core::config::schema::ProfileOverlay;
use orca_core::live::{LiveChoice, LiveEvent, LiveEventBus, LiveQuestion, types};
use orca_webui::hostui::HostUiArgs;
use orca_webui::native::{AgentLiveSession, NativeOptions, QuestionBroker, Rebuilt};
use orca_webui::{LiveSession, SessionFactory, WebUiOptions, WebUiServer};

use crate::{ToolServices, build_registry_in};

/// `ask_user` answered in the browser (`LiveQuestionBroker`).
struct BrowserAsker(Arc<QuestionBroker>);

#[async_trait::async_trait]
impl orca_tools_utility::UserPrompter for BrowserAsker {
    async fn ask(&self, question: &str, options: &[String]) -> Result<String, String> {
        self.0.ask(question, options).await
    }

    /// All the questions at once, with their header, multi-select and option descriptions.
    async fn ask_questions(
        &self,
        questions: &[orca_tools_utility::AskQuestion],
    ) -> Result<Vec<String>, orca_tools_utility::AskError> {
        self.0
            .ask_all(live_questions(questions))
            .await
            .map_err(orca_tools_utility::AskError::Failed)
    }
}

/// The tool's questions as the web UI shows them.
fn live_questions(questions: &[orca_tools_utility::AskQuestion]) -> Vec<LiveQuestion> {
    questions
        .iter()
        .map(|q| {
            let choices = q
                .options
                .iter()
                .map(|o| LiveChoice {
                    label: o.label.clone(),
                    description: o.description.trim().to_string(),
                })
                .collect();
            LiveQuestion::asking(&q.question, &q.header, q.multi_select, choices)
        })
        .collect()
}

/// A web UI session for `cwd`: its questions go to `questions`' browser. It starts without a
/// model too (a fresh install): turns then ask for one to be set in the settings (D116).
fn browser_session(
    config: &OrcaConfig,
    cwd: &Path,
    questions: &Arc<QuestionBroker>,
    scope: &crate::ToolScope,
) -> Result<(AgentSession, ToolServices)> {
    let client = crate::wire_host_client(config, orca_core::logging::process_sink());
    let (registry, services) =
        // Each web UI session has its own processes, task list and Pi jobs (D140).
        crate::build_registry_scoped(
            config,
            cwd,
            Arc::new(BrowserAsker(questions.clone())),
            Some(scope.clone()),
        );
    let mut session = AgentSession::new(config.clone(), client, registry, ToolContext::new(cwd));
    session.startup_probes = true;
    Ok((session, services))
}

/// The config a project session starts from with `profile` and `mode` (C# starts its worker
/// with `--profile` / `--mode`): config.json, the profile, the mode; this process's runtime
/// flags (--sandbox, --allow-dir, --demo) carry over.
async fn config_for(
    base: &OrcaConfig,
    profile: Option<&str>,
    mode: Option<&str>,
) -> Result<(OrcaConfig, Option<ProfileOverlay>), String> {
    let dir = orca_core::config::default_config_dir();
    let mut manager = orca_core::config::ConfigManager::new(Some(&dir));
    manager.load().map_err(|e| e.to_string())?;
    let router_mode = manager.config.lm_studio.is_router();
    if let Some(name) = profile.filter(|p| !p.is_empty() && !router_mode) {
        let mut notices = Vec::new();
        if let Some(e) =
            orca_core::profiles::apply_at_startup(&mut manager, &dir, name, &mut notices).await
        {
            return Err(e);
        }
    }
    if let Some(m) = mode.filter(|m| !m.is_empty()) {
        manager.apply_mode(m)?;
    }
    // Router mode (D149): the router's model metadata, like a profile (never saved).
    if router_mode && !base.demo_mode {
        for n in
            orca_core::router_mode::apply(&mut manager, &orca_core::router_mode::probe_client())
                .await
        {
            tracing::info!("{n}");
        }
    }
    // Local Engines (D156 phase 6): through the local Sothoth this host runs (never saved).
    if !router_mode && !base.demo_mode {
        for n in orca_core::local_sothoth::apply(
            &mut manager,
            &orca_core::router_mode::probe_client(),
            std::time::Duration::from_secs(5),
        )
        .await
        {
            tracing::info!("{n}");
        }
    }
    let overlay = ProfileOverlay::of(&manager);
    let mut config = manager.config.clone();
    config.demo_mode = base.demo_mode;
    config.sandbox_mode = base.sandbox_mode;
    config.allowed_directory = base.allowed_directory.clone();
    Ok((config, overlay))
}

/// [`session_for`] with its usage lines going to `log` (a bench run: its own home's log).
fn session_logged(
    config: &OrcaConfig,
    cwd: &Path,
    log: Option<Arc<dyn orca_core::logging::LogSink>>,
) -> Result<(AgentSession, ToolServices)> {
    let (client, _) = crate::wire_client(config, log, false)?;
    let (registry, services) = build_registry_in(config, cwd);
    let mut session = AgentSession::new(config.clone(), client, registry, ToolContext::new(cwd));
    session.startup_probes = true;
    Ok((session, services))
}

/// Router mode with no model yet (the host started before the router answered): the router's
/// model and metadata for a session about to be made, and their paths as the router overlay
/// (merged into `overlay`). The session's sub-agents are wired from its config and client when
/// it is made, so a model the session only learns at its first turn (the lazy path in
/// `native.rs`) never reaches them: they fail with "no model configured". Unchanged when not
/// router mode, a model is set, or the router still names none.
async fn with_router_model(
    config: OrcaConfig,
    overlay: Option<ProfileOverlay>,
) -> (OrcaConfig, Option<ProfileOverlay>) {
    if config.demo_mode {
        return (config, overlay);
    }
    match orca_core::router_mode::resolve_model(&config, &orca_core::router_mode::probe_client())
        .await
    {
        Some((resolved, paths)) => {
            let overlay = match overlay {
                Some(mut o) => {
                    for p in paths {
                        if !o.paths.contains(&p) {
                            o.paths.push(p);
                        }
                    }
                    o
                }
                None => ProfileOverlay::new(orca_core::config::schema::ROUTER_OVERLAY, paths),
            };
            (resolved, Some(overlay))
        }
        None => (config, overlay),
    }
}

/// [`with_router_model`] from the synchronous session factory (called on the web server's
/// runtime): on a thread of its own, so it never blocks inside the caller's runtime.
fn with_router_model_blocking(config: &OrcaConfig) -> (OrcaConfig, Option<ProfileOverlay>) {
    if config.demo_mode
        || !config.lm_studio.is_router()
        || config.lm_studio.primary_model().is_some()
    {
        return (config.clone(), None);
    }
    let c = config.clone();
    let run = move || {
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            Some(rt.block_on(with_router_model(c, None)))
        })
        .join()
        .ok()
        .flatten()
    };
    let resolved = match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(run)
        }
        _ => run(),
    };
    resolved.unwrap_or_else(|| (config.clone(), None))
}

/// The client a session started without a model gets once the settings name one (D116).
fn client_factory() -> orca_webui::native::ClientFactory {
    Arc::new(|config: &OrcaConfig| {
        crate::wire_host_client(config, orca_core::logging::process_sink())
    })
}

/// Start the live session over `session` with its sub-agents wired (`ToolWiring`): the agent
/// tools, and the agent tabs and bars on `bus`. Also returns the tabs' host, which a session
/// made again (profile or mode change) hands its new agent tools to ([`WebAgentHost::adopt`]).
///
/// [`WebAgentHost::adopt`]: crate::agent_host::WebAgentHost::adopt
fn start_live(
    mut session: AgentSession,
    services: &ToolServices,
    bus: Arc<LiveEventBus>,
    mode: &str,
    mut options: NativeOptions,
) -> (
    Arc<AgentLiveSession>,
    Option<Arc<crate::agent_host::WebAgentHost>>,
) {
    let config_dir = orca_core::config::manager::default_config_dir();
    // The Tools tab's custom tools, registered again when it changes them (TOOLS.md).
    options.tool_sync.get_or_insert_with(|| {
        Arc::new(
            |registry: &mut orca_core::agent::ToolRegistry, config: &OrcaConfig| {
                crate::custom_tools::sync_registry(registry, config);
            },
        )
    });
    let mut web_host = None;
    let agents: Option<Arc<dyn orca_webui::live::AgentHost>> = match crate::wire_agents(
        &mut session,
        &services.agent_tools,
        Some(&config_dir),
        true,
        None,
    ) {
        Ok(manager) => {
            let b = bus.clone();
            let host = Arc::new(
                crate::agent_host::WebAgentHost::new(
                    manager.orchestrator().clone(),
                    session.config.clone(),
                    Arc::new(move || b.in_turn()),
                )
                .with_manager(manager.clone()),
            );
            web_host = Some(host.clone());
            Some(host)
        }
        Err(e) => {
            tracing::warn!("web UI session: no sub-agents: {e}");
            None
        }
    };
    options.agents = agents;
    if options.client_factory.is_none() {
        options.client_factory = Some(client_factory());
    }
    let live = AgentLiveSession::start_with(session, bus.clone(), mode, options);
    if let Some(host) = &web_host {
        host.attach(bus, Some(live.agents_decorator()));
    }
    (live, web_host)
}

fn clock() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Local time is not worth a dependency: UTC, as hh:mm:ss.
    let s = secs % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

fn one_line(text: &str, max: usize) -> String {
    let s = text.replace("\r\n", " ").replace(['\n', '\r'], " ");
    if s.chars().count() <= max {
        s
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// The activity line for an event, as HostUiStartup prints it.
pub fn activity_line(ev: &LiveEvent) -> Option<String> {
    let d = &ev.data;
    let at = clock();
    match ev.kind.as_str() {
        types::USER => Some(format!(
            "[{at}] prompt ({}): {}",
            d["source"].as_str().unwrap_or(""),
            one_line(d["text"].as_str().unwrap_or(""), 80)
        )),
        types::TURN_END => Some(format!(
            "[{at}] turn {} in {:.1}s · {} tokens",
            d["outcome"].as_str().unwrap_or(""),
            d["elapsedMs"].as_f64().unwrap_or(0.0) / 1000.0,
            orca_webui::util::group_thousands(d["tokens"].as_u64().unwrap_or(0) as usize)
        )),
        types::PERMISSION => Some(format!(
            "[{at}] waiting for approval of {} in the browser",
            d["tool"].as_str().unwrap_or("")
        )),
        types::NOTICE if d["level"] == "error" => Some(format!(
            "[{at}] error: {}",
            one_line(d["text"].as_str().unwrap_or(""), 160)
        )),
        _ => None,
    }
}

/// The desktop window's side of the host (`abhoth --desktop`, D110): where the URL goes once the
/// server listens, the signal to stop, and the window's extras.
pub struct DesktopLink {
    /// The URL with the token (or why the server did not start).
    pub ready: std::sync::mpsc::Sender<Result<String, String>>,
    /// Quit from the window or the tray.
    pub stop: tokio::sync::oneshot::Receiver<()>,
    pub hooks: orca_webui::server::DesktopHooks,
}

static DESKTOP_LINK: Mutex<Option<DesktopLink>> = Mutex::new(None);

/// The machine a web host started before its primary session's config was made (so the local
/// Sothoth can route that session too); [`run_with`] gives it to the web server.
static EARLY_MACHINE: Mutex<Option<orca_webui::server::MachineFn>> = Mutex::new(None);

/// Whether this web host runs the machine (and so the local Sothoth): every host but the
/// desktop window's own (the app spawns it) and `--hostui-no-machine`.
pub fn hosts_machine() -> bool {
    cfg!(all(feature = "bridge", feature = "router"))
        && DESKTOP_LINK.lock().unwrap().is_none()
        && !std::env::args().any(|a| a == "--hostui-no-machine")
}

/// Start this web host's machine now (before the primary session's config is made), when it
/// runs one; [`run_with`] then uses it.
pub fn spawn_machine_early() {
    #[cfg(all(feature = "bridge", feature = "router"))]
    if hosts_machine() {
        let mut g = EARLY_MACHINE.lock().unwrap();
        if g.is_none() {
            *g = Some(crate::machine::spawn(
                orca_core::config::default_config_dir(),
                crate::machine::desktop_config,
            ));
        }
    }
}

/// Set by the desktop app before it runs the host: the next [`run`] serves its window.
pub fn set_desktop_link(link: DesktopLink) {
    *DESKTOP_LINK.lock().unwrap() = Some(link);
}

/// `--continue` / `--resume [<id>]` for the web host and the desktop app: the tabs resume their
/// last sessions (as `desktop.restoreTabs` does), and `--resume <id>` resumes that session in
/// the primary tab, opened in the session's folder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resume {
    /// `--continue`, or `--resume` without an id: every tab resumes its session.
    pub restore_all: bool,
    /// `--resume <id>`.
    pub id: Option<String>,
    /// That session's folder, when it still exists (the host starts there).
    pub folder: Option<PathBuf>,
}

impl Resume {
    pub fn of(args: &crate::args::CliArgs, config_dir: &std::path::Path) -> Self {
        let folder = args.resume_session_id.as_deref().and_then(|id| {
            orca_core::session::SessionManager::new(config_dir)
                .load(id)
                .ok()
                .flatten()
                .and_then(|s| s.working_directory)
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
        });
        Self {
            restore_all: args.continue_session || args.resume_picker,
            id: args.resume_session_id.clone(),
            folder,
        }
    }

    /// What the web server keeps: on for the desktop app (resuming when `desktop.restoreTabs`
    /// is on) and whenever a flag asks for it; `None`: sessions are not kept.
    pub fn keeping(
        &self,
        desktop: bool,
        restore_tabs: bool,
        home: &std::path::Path,
    ) -> Option<orca_webui::projects::saved::SessionKeeping> {
        (desktop || self.restore_all || self.id.is_some()).then(|| {
            orca_webui::projects::saved::SessionKeeping {
                dir: home.join("sessions"),
                restore: (desktop && restore_tabs) || self.restore_all,
                resume: self.id.clone(),
            }
        })
    }
}

pub async fn run(
    args: HostUiArgs,
    config: OrcaConfig,
    cwd: PathBuf,
    overlay: Option<ProfileOverlay>,
    resume: Resume,
) -> Result<i32> {
    let desktop = DESKTOP_LINK.lock().unwrap().take();
    run_with(args, config, cwd, overlay, desktop, resume).await
}

/// [`run`], or the host of the desktop window when `desktop` is set.
pub async fn run_with(
    args: HostUiArgs,
    config: OrcaConfig,
    cwd: PathBuf,
    overlay: Option<ProfileOverlay>,
    desktop: Option<DesktopLink>,
    resume: Resume,
) -> Result<i32> {
    let (ready, mut stop, hooks) = match desktop {
        Some(d) => (Some(d.ready), Some(d.stop), Some(d.hooks)),
        None => (None, None, None),
    };
    let fail = |text: String| {
        if let Some(r) = &ready {
            let _ = r.send(Err(text));
        }
    };
    if args.tui {
        say_err!("abhoth: --tui needs the interactive mode, which is not ported to Rust yet.");
        return Ok(2);
    }
    let bus = Arc::new(LiveEventBus::new());
    let questions = Arc::new(QuestionBroker::new(bus.clone()));
    // Router mode: the session (and its sub-agents) starts on the router's model when it
    // answers now; otherwise its first turn asks again (native.rs).
    let (session_config, overlay) = with_router_model(config.clone(), overlay).await;
    let (mut session, mut services) =
        browser_session(&session_config, &cwd, &questions, &crate::ToolScope::new())?;
    services
        .start_mcp(&config, &cwd, &mut session.registry)
        .await;
    // The primary session's profile and mode are set where it was started, as in C#.
    let (primary, _) = start_live(
        session,
        &services,
        bus.clone(),
        "headless",
        NativeOptions {
            overlay,
            questions: Some(questions.clone()),
            ..Default::default()
        },
    );

    let others: Arc<Mutex<Vec<ToolServices>>> = Arc::new(Mutex::new(Vec::new()));
    let factory_config = config.clone();
    let factory_services = others.clone();
    let factory: SessionFactory = Arc::new(move |folder: &str| -> Arc<dyn LiveSession> {
        let dir = PathBuf::from(folder);
        let bus = Arc::new(LiveEventBus::new());
        let questions = Arc::new(QuestionBroker::new(bus.clone()));
        // One scope per project, kept when its session is made again for another profile.
        let scope = crate::ToolScope::new();
        // Router mode: the router's model now, so the sub-agents wired below have it too.
        let (session_config, overlay) = with_router_model_blocking(&factory_config);
        match browser_session(&session_config, &dir, &questions, &scope) {
            Ok((s, svc)) => {
                // The project's profile and mode: the session is made again with them before
                // its next turn (C# restarts the worker with --profile / --mode).
                let (base, keep, q, sc) = (
                    factory_config.clone(),
                    factory_services.clone(),
                    questions.clone(),
                    scope.clone(),
                );
                // The tabs' host, once started: a session made again gives it its agent tools.
                let tabs: Arc<Mutex<Option<Arc<crate::agent_host::WebAgentHost>>>> =
                    Arc::new(Mutex::new(None));
                let tabs_for_rebuild = tabs.clone();
                let rebuild: orca_webui::native::RebuildFn = Arc::new(
                    move |profile: Option<String>,
                          mode: Option<String>,
                          team: Option<orca_webui::native::TeamRef>| {
                        let (base, keep, q, dir, sc, tabs) = (
                            base.clone(),
                            keep.clone(),
                            q.clone(),
                            dir.clone(),
                            sc.clone(),
                            tabs_for_rebuild.clone(),
                        );
                        Box::pin(async move {
                            let (mut config, overlay) =
                                config_for(&base, profile.as_deref(), mode.as_deref()).await?;
                            // The project's team (docs/design/TEAMS.md): its Lead and members.
                            config.agent.selected_team = team;
                            let (mut session, svc) = browser_session(&config, &dir, &q, &sc)
                                .map_err(|e| e.to_string())?;
                            // The agent tools again, on a new orchestrator: the tabs follow it
                            // (they keep listing the earlier agents), or the agents this
                            // session's Lead spawns would get no tab or bar.
                            let home = orca_core::config::manager::default_config_dir();
                            match crate::wire_agents(
                                &mut session,
                                &svc.agent_tools,
                                Some(&home),
                                true,
                                None,
                            ) {
                                Ok(manager) => {
                                    let host = tabs.lock().unwrap().clone();
                                    if let Some(host) = host {
                                        host.adopt(manager, session.config.clone());
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!("rebuilt web UI session: no sub-agents: {e}")
                                }
                            }
                            keep.lock().unwrap().push(svc);
                            Ok(Rebuilt { session, overlay })
                        })
                    },
                );
                let (live, host) = start_live(
                    s,
                    &svc,
                    bus,
                    "worker",
                    NativeOptions {
                        overlay,
                        questions: Some(questions),
                        rebuild: Some(rebuild),
                        ..Default::default()
                    },
                );
                *tabs.lock().unwrap() = host;
                factory_services.lock().unwrap().push(svc);
                live
            }
            Err(e) => Arc::new(FailedSession {
                bus: Arc::new(LiveEventBus::new()),
                folder: folder.to_string(),
                error: e.to_string(),
            }),
        }
    });

    let token = args
        .token
        .clone()
        .unwrap_or_else(orca_webui::util::new_token);
    let mut options = WebUiOptions::new(token);
    options.host = args.endpoint.host.clone();
    // Accounts (D140): abhoth.db in the state home; the old single account (webui/account.json)
    // becomes the first admin; ABHOTH_ADMIN_USER + ABHOTH_ADMIN_PASSWORD_FILE create one
    // headless. --hostui-login: an exposed server (the launch token only unlocks the setup).
    options.login = orca_webui::login::LoginOptions {
        exposed: args.login,
        trusted_proxies: args.trusted_proxies.clone(),
        require_totp: args.require_totp,
        legacy_dir: Some(args.state_dir.clone()),
        bootstrap_user: orca_core::brand::env_var("ADMIN_USER"),
        bootstrap_password_file: orca_core::brand::env_var("ADMIN_PASSWORD_FILE")
            .map(PathBuf::from),
        ..Default::default()
    };
    options.port = args.endpoint.port;
    options.session_factory = Some(factory);
    // Router mode (D149): the router owns the layouts, so there are no inference profiles.
    options.profiles_url = if config.lm_studio.is_router() {
        None
    } else {
        orca_core::profiles::resolve_server_url(&config)
    };
    // The router's control plane (ROUTER-CONFIG.md 11): ABHOTH_ROUTER_URL + ABHOTH_ROUTER_TOKEN_FILE.
    // Without them, a Sothoth started in this process (--with-sothoth) is linked from its own
    // flags and access.accounts_token, so its admin tabs show in the settings.
    options.router = match orca_webui::router_admin::RouterLink::from_env() {
        Ok(Some(link)) => Some(link),
        Ok(None) => crate::together::local_router_link(),
        Err(e) => {
            tracing::warn!("router link off: {e}");
            None
        }
    };
    // Where the parts started here are: /sothoth/, /comfyui/, /nodens/ and the Parts menu.
    options.parts = crate::together::local_urls();
    options.profiles_cache_file =
        Some(orca_core::config::default_config_dir().join("profiles-cache.json"));
    options.config_home = Some(orca_core::config::default_config_dir());
    options.tools = Some(Arc::new(crate::tool_host::CliToolHost::new()));
    // Generated images (imageGen.outputDirectory), read on each request so a settings change
    // applies.
    #[cfg(feature = "image")]
    {
        let live = primary.clone();
        options.image_directory = Some(Arc::new(move || {
            Some(orca_tools_image::generate::resolve_output_directory(
                &live.config().image_gen,
            ))
        }));
    }
    if let Some(dir) = &args.bench_dir {
        options.bench = Some(bench_options(dir, &args, &config, others.clone()));
    }
    // --hostui-glance: the Glance page (SUPERVISOR.md 12); parse() already checked the flags.
    options.glance = args.glance_options().ok().flatten();
    // Shared sessions (D160): the desktop app syncs its sessions to the web UI host (the hub),
    // by default in router mode, to the web UI that issues the router's keys.
    if hooks.is_some() {
        options.sync = Some(sync_options(primary.clone()));
    }
    // Restore tabs on launch: each tab's conversation is kept and resumed.
    options.sessions = resume.keeping(
        hooks.is_some(),
        config.desktop.restore_tabs,
        &orca_core::config::manager::default_config_dir(),
    );
    // The desktop app makes its own local admin on the first start (D142).
    options.login.local_admin = hooks.is_some();
    options.desktop = hooks;
    // This machine (MACHINE.md) and Local Engines (LOCAL-ENGINES.md) without the window, for
    // the host's admins: on every web host (D156) unless --hostui-no-machine. The older
    // --hostui-machine flag is still accepted (it is the default now).
    #[cfg(all(feature = "bridge", feature = "router"))]
    if options.desktop.is_none() && !std::env::args().any(|a| a == "--hostui-no-machine") {
        options.machine = Some(EARLY_MACHINE.lock().unwrap().take().unwrap_or_else(|| {
            crate::machine::spawn(
                orca_core::config::default_config_dir(),
                crate::machine::desktop_config,
            )
        }));
    }
    let mut server = match WebUiServer::start(options, primary.clone()).await {
        Ok(s) => s,
        Err(e) => {
            fail(e.to_string());
            say_err!("abhoth: could not start the web UI: {e}");
            primary.shutdown().await;
            return Ok(1);
        }
    };

    say!(
        "{} {} — web UI (headless)",
        orca_core::brand::PRODUCT_NAME,
        crate::version()
    );
    // An exposed server prints no token once an admin exists (the token would only open the
    // setup, which is closed by then).
    let setup = server.setup_needed();
    let url = if args.login && !setup {
        server.base_url().to_string()
    } else {
        server.url_with_token()
    };
    if ready.is_some() {
        // The desktop window: the token never leaves this process.
        say!("● Desktop window on {}", server.base_url());
    } else {
        say!("● Web UI {url}");
    }
    if setup && ready.is_none() {
        say!(
            "  First run: the URL above opens the setup of the admin account (or {} admin create <name>).",
            orca_core::brand::BINARY_NAME
        );
    }
    if args.login {
        if args.trusted_proxies.is_empty() {
            say!("  Sign-in mode; plain HTTP only from this machine.");
        } else {
            let proxies: Vec<String> = args.trusted_proxies.iter().map(|p| p.to_string()).collect();
            say!(
                "  Sign-in mode; HTTPS through {} (plain HTTP only from this machine).",
                proxies.join(", ")
            );
        }
    } else if args.endpoint.is_lan() {
        say!("  Open to the network: anyone with the URL's token is signed in as the admin.");
    }
    say!("Working folder: {}", cwd.display());
    say!("Ctrl+C stops it.");
    let _log = bus.subscribe(|ev| {
        if let Some(line) = activity_line(ev) {
            say!("{line}");
        }
    });
    if let Some(r) = &ready {
        // The desktop window opens the URL itself (the token stays in this process).
        let _ = r.send(Ok(server.url_with_token()));
    } else if args.open && !open_browser(&url) {
        say_err!("abhoth: could not open a browser; open the URL yourself.");
    }

    // Ctrl+C: cancel a running turn, else stop. The desktop window's Quit stops at once.
    loop {
        let ctrl_c = tokio::signal::ctrl_c();
        match stop.as_mut() {
            Some(quit) => {
                tokio::select! {
                    _ = quit => {
                        primary.cancel().await;
                        break;
                    }
                    r = ctrl_c => {
                        if r.is_err() || !primary.cancel().await {
                            break;
                        }
                    }
                }
            }
            None => {
                if ctrl_c.await.is_err() || !primary.cancel().await {
                    break;
                }
            }
        }
    }
    primary.permissions().deny_all();
    questions.cancel_all();
    server.stop().await;
    primary.shutdown().await;
    services.shutdown().await;
    let rest: Vec<ToolServices> = std::mem::take(&mut *others.lock().unwrap());
    for mut s in rest {
        s.shutdown().await;
    }
    Ok(0)
}

/// `HostUiSetup.BenchOptionsFor`: the bench runner of `--hostui-bench`. Each run gets an
/// in-process native session in its workspace, configured from the run's own home
/// (OPENORCA_HOME/config.json: the arm's lead mode and settings); the base config is this
/// process's config.json. C# starts a worker process per run instead (decision D74).
fn bench_options(
    dir: &Path,
    args: &HostUiArgs,
    config: &OrcaConfig,
    others: Arc<Mutex<Vec<ToolServices>>>,
) -> orca_webui::bench::BenchOptions {
    let full = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let home = orca_core::config::default_config_dir();
    let script = orca_core::brand::env_var("BENCHKIT")
        .ok_or(std::env::VarError::NotPresent)
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(Path::to_path_buf))
                .unwrap_or_default()
                .join("bench")
                .join("benchkit.py")
        });
    let kit = args
        .bench_kit
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("kit"));
    let factory: orca_webui::bench::BenchSessionFactory = Arc::new(
        move |folder: &str,
              env: &std::collections::BTreeMap<String, String>|
              -> Arc<dyn LiveSession> {
            let failed = |error: String| -> Arc<dyn LiveSession> {
                Arc::new(FailedSession {
                    bus: Arc::new(LiveEventBus::new()),
                    folder: folder.to_string(),
                    error,
                })
            };
            let run_home = env.get("OPENORCA_HOME").map(PathBuf::from);
            let config = match crate::load_config(run_home.as_deref()) {
                Ok(c) => c,
                Err(e) => return failed(format!("{e:#}")),
            };
            // The run's "Slot usage" lines go to its own home's log, where the bench reads
            // them (C#: the worker process logs to its OPENORCA_HOME).
            let log = run_home.as_deref().map(|h| {
                orca_core::logging::FileLog::open(h) as Arc<dyn orca_core::logging::LogSink>
            });
            match session_logged(&config, Path::new(folder), log) {
                Ok((s, svc)) => {
                    let (live, _) = start_live(
                        s,
                        &svc,
                        Arc::new(LiveEventBus::new()),
                        "worker",
                        NativeOptions::default(),
                    );
                    others.lock().unwrap().push(svc);
                    live
                }
                Err(e) => failed(e.to_string()),
            }
        },
    );
    let mut o = orca_webui::bench::BenchOptions::new(
        full(dir),
        full(&kit),
        script,
        home.join("config.json"),
        factory,
    );
    o.registry_url = config
        .slots
        .as_ref()
        .filter(|s| s.enabled)
        .and_then(|s| s.registry_url.clone());
    o.power_env_file = args.bench_power.as_deref().map(PathBuf::from);
    if let Ok(repo) = std::env::var("REALTASKS_REPO")
        && !repo.is_empty()
    {
        o.environment.insert("REALTASKS_REPO".into(), repo);
    }
    // ABHOTH_BENCH_QUIET_WINDOW=off: no 06:45-07:30 UK quiet window (the end-to-end test, so it
    // runs a suite whatever the time of day). Anything else keeps the window.
    if orca_core::brand::env_var("BENCH_QUIET_WINDOW").as_deref() == Some("off") {
        o.quiet_from = 0;
        o.quiet_to = 0;
    }
    o
}

/// A project whose session could not be built: its tab shows why.
struct FailedSession {
    bus: Arc<LiveEventBus>,
    folder: String,
    error: String,
}

#[async_trait::async_trait]
impl LiveSession for FailedSession {
    fn bus(&self) -> Arc<LiveEventBus> {
        self.bus.clone()
    }

    fn working_directory(&self) -> String {
        self.folder.clone()
    }

    fn mode(&self) -> String {
        "worker".into()
    }

    async fn get_snapshot(&self) -> Result<orca_core::live::LiveSnapshot, String> {
        Err(self.error.clone())
    }

    async fn submit_prompt(&self, _text: &str, _source: &str) -> Option<String> {
        Some(format!(
            "This project's session failed to start: {}",
            self.error
        ))
    }

    async fn cancel(&self) -> bool {
        false
    }

    async fn resolve_permission(&self, _id: &str, _decision: &str) -> bool {
        false
    }
}

/// Opens `url` in the system browser. `ABHOTH_BROWSER` (a program, run with the URL as its one
/// argument) replaces the system browser when set: for tests, or to pick another browser.
///
/// Windows: ShellExecute, never `cmd /C start`: cmd splits the command line at `&`, so a URL
/// with a query (`?a=1&b=2`, every sign-in link) was cut short, and the rest ran as a command.
pub(crate) fn open_browser(url: &str) -> bool {
    if let Some(program) = std::env::var_os("ABHOTH_BROWSER").filter(|p| !p.is_empty()) {
        return std::process::Command::new(program).arg(url).spawn().is_ok();
    }
    #[cfg(windows)]
    {
        shell_open(url)
    }
    #[cfg(not(windows))]
    {
        spawn_opener(url)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn shell_open(url: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call; the rest may be null.
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Above 32 is success (the HINSTANCE is only a status code).
    r as isize > 32
}

#[cfg(not(windows))]
fn spawn_opener(url: &str) -> bool {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.spawn().is_ok()
}

/// How the desktop app syncs its sessions (D160): named after this machine; the hub is found
/// from the router the app is connected to (its `keyUrl`, the web UI that issues its keys).
fn sync_options(
    primary: Arc<orca_webui::native::AgentLiveSession>,
) -> orca_webui::sync_client::SyncOptions {
    use orca_webui::sync_client::{HubGuess, SyncOptions, origin};
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or_else(|| "this computer".into());
    SyncOptions {
        device_name: format!("{} desktop on {host}", orca_core::brand::PRODUCT_NAME),
        platform: std::env::consts::OS.into(),
        version: crate::version().to_string(),
        find_hub: Some(Arc::new(move || {
            let lm = primary.config().lm_studio;
            Box::pin(async move {
                if !lm.is_router() {
                    return HubGuess::default();
                }
                let key = lm
                    .api_key_env
                    .as_deref()
                    .filter(|e| !e.trim().is_empty())
                    .and_then(|e| std::env::var(e).ok())
                    .unwrap_or_else(|| lm.api_key.clone());
                let root = orca_core::router_mode::root_of(&lm.base_url);
                let info = orca_core::router_mode::identify(
                    &root,
                    &orca_core::router_mode::probe_client(),
                )
                .await
                .ok()
                .flatten();
                HubGuess {
                    hub: info.and_then(|i| i.auth.key_url).and_then(|u| origin(&u)),
                    router_mode: true,
                    router_key: orca_core::router_mode::is_router_key(&key).then_some(key),
                }
            })
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A router answering every request with `body` (its model list).
    async fn fake_router(body: serde_json::Value) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let body = body.to_string();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let _ = s.read(&mut buf).await;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(reply.as_bytes()).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        format!("http://{addr}/v1")
    }

    /// A project session made from a router-mode config with no model (the host started before
    /// the router answered) gets the router's model when it is made, not only at its first turn,
    /// so the sub-agents wired from its client have a model too (they failed with "no model
    /// configured: set lmStudio.models or pass a model").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_project_session_in_router_mode_starts_on_the_routers_model() {
        let mut c = OrcaConfig::default();
        c.lm_studio.connection = Some("router".into());
        c.lm_studio.api_key = "abk_test_key_0123456789abcdef".into();
        assert!(c.lm_studio.models.is_empty());
        c.lm_studio.base_url = fake_router(json!({"principal": "user:t#1",
            "models": [{"id": "qwen-test", "contextWindow": 32768, "status": "live", "kind": "local"}]}))
        .await;
        let (got, overlay) = with_router_model_blocking(&c);
        assert_eq!(got.lm_studio.primary_model(), Some("qwen-test"));
        let overlay = overlay.expect("the router's values go in an overlay");
        assert_eq!(overlay.profile, orca_core::config::schema::ROUTER_OVERLAY);
        assert!(overlay.paths.iter().any(|p| p == "lmStudio.models"));
        // the session's client (which wire_agents hands the sub-agents) has the model
        let client = crate::wire_host_client(&got, None);
        assert_eq!(
            client.settings().default_model.as_deref(),
            Some("qwen-test")
        );
        // a config with its model, or not in router mode, is left as it is
        let (same, none) = with_router_model_blocking(&got);
        assert_eq!(same.lm_studio.primary_model(), Some("qwen-test"));
        assert!(none.is_none());
    }

    /// The router down: the config is unchanged (the first turn asks again, as before).
    #[test]
    fn a_router_that_does_not_answer_leaves_the_config_alone() {
        let mut c = OrcaConfig::default();
        c.lm_studio.connection = Some("router".into());
        c.lm_studio.base_url = format!("http://127.0.0.1:{}/v1", orca_testkit::closed_port());
        let (got, overlay) = with_router_model_blocking(&c);
        assert!(got.lm_studio.primary_model().is_none());
        assert!(overlay.is_none());
    }

    fn ev(kind: &str, data: serde_json::Value) -> LiveEvent {
        LiveEvent {
            seq: 1,
            kind: kind.into(),
            at: String::new(),
            data,
        }
    }

    #[test]
    fn activity_lines() {
        let l = activity_line(&ev(
            types::USER,
            json!({"text": "fix\nit", "source": "web"}),
        ))
        .unwrap();
        assert!(l.ends_with("prompt (web): fix it"), "{l}");
        let l = activity_line(&ev(
            types::TURN_END,
            json!({"elapsedMs": 1500, "tokens": 1234, "outcome": "done"}),
        ))
        .unwrap();
        assert!(l.ends_with("turn done in 1.5s · 1,234 tokens"), "{l}");
        assert!(
            activity_line(&ev(types::NOTICE, json!({"level": "warning", "text": "x"}))).is_none()
        );
        assert!(activity_line(&ev(types::ASSISTANT_DELTA, json!({"text": "x"}))).is_none());
    }
}

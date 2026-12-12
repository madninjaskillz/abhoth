//! The live status line of a running turn, on the panel's info line (the row above the input
//! bar): the drifting blob, what the turn is doing now (`orca_core::live::phase`), how long
//! that has taken and, while tokens stream, how many and how fast.
//!
//! ```text
//!      ~~●   Waiting for qwen4-35b-a3b to start · 3.2s                    ctrl+c to stop
//!     ~~●    Thinking · 12.4s · ~142 tokens · 11.5 tok/s                  ctrl+c to stop
//!    ~~●     Running bash · cargo test · 8.0s · 2 sub-agents              ctrl+c to stop
//! ```
//!
//! The phase comes from the turn's observer (real signals only); this draws it from its own
//! thread every 120 ms, so the clock keeps moving while nothing arrives. Without the panel (a
//! terminal under 11 rows, piped output, `-p`) nothing is drawn.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use orca_core::live::phase::{PhaseTracker, PhaseView, format_elapsed, format_tokens};
use orca_core::orchestration::AgentOrchestrator;

use crate::ui::console::{cell_width, ellipsize};
use crate::ui::theme::ACCENT_XTERM;

use super::panel::TerminalPanel;

/// The turn's phase, shared between its observer (writes) and the status line (reads).
pub type SharedTracker = Arc<Mutex<PhaseTracker>>;

const TICK: Duration = Duration::from_millis(120);
const HINT: &str = "ctrl+c to stop";

// Animation frames: a little blob of Abhoth drifting, its tendrils trailing.
pub(crate) const FRAMES: [&str; 8] = [
    "   ~~●     ",
    "    ~~●    ",
    "     ~~●   ",
    "      ~~●  ",
    "       ~~● ",
    "      ~~●  ",
    "     ~~●   ",
    "    ~~●    ",
];

/// What one frame of the line shows.
#[derive(Debug, Clone, PartialEq)]
pub struct LineModel {
    pub view: PhaseView,
    /// A prompt (permission, question picker) is waiting for the user, and for how long.
    pub asking: Option<Duration>,
    /// Sub-agents running now.
    pub sub_agents: usize,
}

/// The words of the line (no blob, no colour): label, time, tokens, sub-agents.
pub fn line_text(m: &LineModel) -> (String, String) {
    if let Some(waited) = m.asking {
        return (
            "Waiting for your answer".into(),
            format!(" \u{b7} {}", format_elapsed(waited)),
        );
    }
    let mut tail = format!(
        " \u{b7} {}{}",
        format_elapsed(m.view.elapsed),
        format_tokens(m.view.tokens, m.view.elapsed)
    );
    if m.sub_agents > 0 {
        tail.push_str(&format!(
            " \u{b7} {} sub-agent{}",
            m.sub_agents,
            if m.sub_agents == 1 { "" } else { "s" }
        ));
    }
    (m.view.label.clone(), tail)
}

/// The line as ANSI text, at most `width` − 1 cells: blob and label in the accent, the rest
/// dim, the stop hint at the right when there is room. The label is what gives way.
pub fn render_line(m: &LineModel, frame: usize, width: usize) -> String {
    let cols = width.saturating_sub(1);
    let blob = FRAMES[frame % FRAMES.len()];
    let (label, mut tail) = line_text(m);
    let fixed = cell_width(blob) + 1;
    if cols < fixed + 8 {
        return String::new();
    }
    let room = cols - fixed;
    // Tokens and sub-agents go before the label is cut.
    if cell_width(&label) + cell_width(&tail) > room {
        let time = match m.asking {
            Some(w) => w,
            None => m.view.elapsed,
        };
        tail = format!(" \u{b7} {}", format_elapsed(time));
    }
    let label = ellipsize(&label, room.saturating_sub(cell_width(&tail)).max(4));
    let used = fixed + cell_width(&label) + cell_width(&tail);
    let hint = if m.asking.is_none() && used + 2 + cell_width(HINT) <= cols {
        format!(
            "{}\x1b[2m\x1b[38;5;244m{HINT}\x1b[0m",
            " ".repeat(cols - used - cell_width(HINT))
        )
    } else {
        String::new()
    };
    format!(
        "\x1b[38;5;{ACCENT_XTERM}m{blob} \x1b[1m{label}\x1b[0m\x1b[38;5;244m{tail}\x1b[0m{hint}"
    )
}

/// Draws the status line while a turn runs; dropping it clears the line.
pub struct StatusLine {
    tracker: SharedTracker,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
    panel: TerminalPanel,
}

impl StatusLine {
    /// Start drawing on `panel`'s info line; `None` when the panel is not up (nothing is
    /// drawn then). `orchestrator`: where running sub-agents are counted.
    pub fn start(
        panel: &TerminalPanel,
        orchestrator: Option<Arc<AgentOrchestrator>>,
    ) -> Option<Self> {
        if !panel.is_active() {
            return None;
        }
        let tracker: SharedTracker = Arc::new(Mutex::new(PhaseTracker::new()));
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let (t, s, p) = (tracker.clone(), stop.clone(), panel.clone());
        let thread = std::thread::Builder::new()
            .name("status-line".into())
            .spawn(move || {
                let mut frame = 0usize;
                let mut asking_since: Option<Instant> = None;
                let mut last = String::new();
                let (lock, cvar) = &*s;
                let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
                while !*stopped {
                    let asking = if crate::ui::prompt::prompt_reading() {
                        Some(asking_since.get_or_insert_with(Instant::now).elapsed())
                    } else {
                        asking_since = None;
                        None
                    };
                    let model = LineModel {
                        view: t.lock().unwrap_or_else(|e| e.into_inner()).view(),
                        asking,
                        sub_agents: orchestrator.as_ref().map_or(0, |o| {
                            o.get_all_agents().iter().filter(|a| a.is_active()).count()
                        }),
                    };
                    let line = render_line(&model, frame, p.width());
                    if line != last {
                        p.write_info_line(&line);
                        last = line;
                    }
                    frame = (frame + 1) % FRAMES.len();
                    let (guard, _) = cvar
                        .wait_timeout(stopped, TICK)
                        .unwrap_or_else(|e| e.into_inner());
                    stopped = guard;
                }
            })
            .ok()?;
        Some(Self {
            tracker,
            stop,
            thread: Some(thread),
            panel: panel.clone(),
        })
    }

    /// The tracker the turn's observer feeds.
    pub fn tracker(&self) -> SharedTracker {
        self.tracker.clone()
    }
}

impl Drop for StatusLine {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.stop;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.panel.clear_info_line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::console::strip_ansi;
    use orca_core::live::phase::TurnPhase;

    fn model(phase: Option<TurnPhase>, secs: u64, tokens: Option<u64>) -> LineModel {
        let label = match &phase {
            Some(p) => p.label(),
            None => "Working".into(),
        };
        LineModel {
            view: PhaseView {
                phase,
                label,
                elapsed: Duration::from_secs(secs),
                tokens,
            },
            asking: None,
            sub_agents: 0,
        }
    }

    #[test]
    fn the_line_says_what_how_long_and_how_fast() {
        let m = model(Some(TurnPhase::Thinking), 12, Some(138));
        let line = strip_ansi(&render_line(&m, 0, 100));
        assert!(
            line.starts_with(
                "   ~~●      Thinking \u{b7} 12.0s \u{b7} ~138 tokens \u{b7} 11.5 tok/s"
            ),
            "{line:?}"
        );
        assert!(line.ends_with("ctrl+c to stop"));
        assert_eq!(cell_width(&line), 99);
    }

    #[test]
    fn a_tool_shows_its_name_and_argument_and_running_sub_agents() {
        let mut m = model(
            Some(TurnPhase::RunningTool {
                name: "bash".into(),
                summary: Some("cargo test".into()),
            }),
            8,
            None,
        );
        m.sub_agents = 2;
        let line = strip_ansi(&render_line(&m, 3, 100));
        assert!(
            line.contains("Running bash \u{b7} cargo test \u{b7} 8.0s \u{b7} 2 sub-agents"),
            "{line:?}"
        );
    }

    #[test]
    fn a_waiting_prompt_takes_the_line() {
        let mut m = model(Some(TurnPhase::Writing), 3, Some(9));
        m.asking = Some(Duration::from_secs(5));
        let line = strip_ansi(&render_line(&m, 0, 100));
        assert!(
            line.contains("Waiting for your answer \u{b7} 5.0s"),
            "{line:?}"
        );
        assert!(!line.contains("ctrl+c"));
        assert!(!line.contains("Writing"));
    }

    #[test]
    fn the_line_never_passes_the_width_and_the_label_gives_way() {
        let long = TurnPhase::WaitingForCard {
            model: "qwen3.8-flash-next".into(),
            reason: "card A is busy; card B is busy; the switch window is closed until 07:30"
                .into(),
        };
        for width in [30, 60, 80, 100, 160] {
            let m = model(Some(long.clone()), 75, None);
            let line = strip_ansi(&render_line(&m, 2, width));
            assert!(cell_width(&line) < width, "{width}: {line:?}");
            assert!(line.contains("1m 15s"), "{width}: {line:?}");
        }
        let line = strip_ansi(&render_line(&model(Some(long), 75, None), 0, 80));
        assert!(line.contains('\u{2026}'));
        // No room at all: nothing rather than a broken line.
        assert_eq!(render_line(&model(None, 1, None), 0, 15), "");
    }

    #[test]
    fn between_steps_it_still_shows_the_clock() {
        let line = strip_ansi(&render_line(&model(None, 2, None), 0, 80));
        assert!(line.contains("Working \u{b7} 2.0s"), "{line:?}");
    }

    #[test]
    fn frames_are_all_the_same_width() {
        let w = cell_width(FRAMES[0]);
        assert!(FRAMES.iter().all(|f| cell_width(f) == w));
    }
}

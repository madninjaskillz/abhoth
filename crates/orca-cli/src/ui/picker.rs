//! The question picker: one to four multiple-choice questions answered with the keyboard.
//!
//! Each question shows a short header chip, its text and numbered options (a label and what
//! it means), single- or multi-select, with an "Other" row for a typed answer. Arrow keys or
//! the number keys choose, Enter confirms, Esc cancels. Several questions are stepped through
//! (Left / Right, Tab) and end on a review page before they are submitted.
//!
//! [`Picker`] is the state: [`Picker::key`] takes a key and [`Picker::lines`] gives the lines
//! to draw, so it is tested without a terminal. [`run`] draws it and reads the keys;
//! [`pick_one`] is the same picker for one question without "Other" (a plain choice).

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::console::{Console, cell_width};
use super::markup::escape;
use super::prompt;
use super::theme::ACCENT;

/// One choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickItem {
    pub label: String,
    /// What choosing it means (may be empty).
    pub description: String,
}

impl PickItem {
    pub fn new(label: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: description.into(),
        }
    }
}

/// A label without its trailing "(Recommended)", and whether it had one.
fn recommended_label(label: &str) -> (&str, bool) {
    let trimmed = label.trim_end();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in ["(recommended)", "[recommended]"] {
        if lower.ends_with(suffix) {
            let bare = trimmed[..trimmed.len() - suffix.len()].trim_end();
            if !bare.is_empty() {
                return (bare, true);
            }
        }
    }
    (label, false)
}

/// One question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickQuestion {
    /// A short label shown as a chip (may be empty).
    pub header: String,
    pub question: String,
    pub items: Vec<PickItem>,
    /// Several items may be ticked.
    pub multi: bool,
    /// An "Other" row takes a typed answer.
    pub allow_other: bool,
}

/// The answer to one question: the chosen items (in the question's order) and the typed text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickAnswer {
    pub picked: Vec<usize>,
    pub other: Option<String>,
}

impl PickAnswer {
    pub fn is_empty(&self) -> bool {
        self.picked.is_empty() && self.other.is_none()
    }

    /// The answer as text: the chosen labels and the typed text, joined with ", ".
    pub fn text(&self, question: &PickQuestion) -> String {
        let mut parts: Vec<String> = self
            .picked
            .iter()
            .filter_map(|i| question.items.get(*i))
            .map(|i| i.label.clone())
            .collect();
        if let Some(o) = &self.other {
            parts.push(o.clone());
        }
        parts.join(", ")
    }
}

/// What a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Continue,
    Submit,
    Cancel,
}

#[derive(Debug, Clone, Default)]
struct Draft {
    picked: Vec<usize>,
    /// The text typed on the "Other" row.
    other: String,
    /// The typed text is (part of) the answer.
    other_on: bool,
}

impl Draft {
    fn answer(&self) -> PickAnswer {
        let other = self.other.trim();
        PickAnswer {
            picked: self.picked.clone(),
            other: (self.other_on && !other.is_empty()).then(|| other.to_string()),
        }
    }
}

/// The picker's state.
pub struct Picker {
    questions: Vec<PickQuestion>,
    drafts: Vec<Draft>,
    /// The question shown; `questions.len()` is the review page.
    page: usize,
    cursor: usize,
}

const REVIEW_ROWS: [&str; 2] = ["Submit answers", "Cancel"];

impl Picker {
    pub fn new(questions: Vec<PickQuestion>) -> Self {
        let drafts = vec![Draft::default(); questions.len()];
        Self {
            questions,
            drafts,
            page: 0,
            cursor: 0,
        }
    }

    /// The answers so far, one per question.
    pub fn answers(&self) -> Vec<PickAnswer> {
        self.drafts.iter().map(Draft::answer).collect()
    }

    fn reviewing(&self) -> bool {
        self.page >= self.questions.len()
    }

    fn rows(&self) -> usize {
        if self.reviewing() {
            return REVIEW_ROWS.len();
        }
        let q = &self.questions[self.page];
        q.items.len() + usize::from(q.allow_other)
    }

    /// The cursor is on the "Other" row, so typed characters are its text.
    fn typing(&self) -> bool {
        !self.reviewing() && {
            let q = &self.questions[self.page];
            q.allow_other && self.cursor == q.items.len()
        }
    }

    fn go_to(&mut self, page: usize) {
        self.page = page.min(self.questions.len());
        self.cursor = if self.reviewing() {
            0
        } else {
            let d = &self.drafts[self.page];
            match d.picked.first() {
                Some(i) => *i,
                None if d.other_on => self.questions[self.page].items.len(),
                None => 0,
            }
        };
    }

    /// The question is answered: on to the next, the review page, or done.
    fn advance(&mut self) -> Step {
        if self.questions.len() == 1 {
            return Step::Submit;
        }
        self.go_to(self.page + 1);
        Step::Continue
    }

    fn toggle(&mut self, row: usize) {
        let d = &mut self.drafts[self.page];
        match d.picked.iter().position(|i| *i == row) {
            Some(at) => {
                d.picked.remove(at);
            }
            None => {
                d.picked.push(row);
                d.picked.sort_unstable();
            }
        }
    }

    /// Choose `row` of a single-select question and move on.
    fn choose(&mut self, row: usize) -> Step {
        let d = &mut self.drafts[self.page];
        d.picked = vec![row];
        d.other_on = false;
        self.advance()
    }

    /// Enter on a question page.
    fn confirm(&mut self) -> Step {
        let q = &self.questions[self.page];
        let (multi, items) = (q.multi, q.items.len());
        let on_other = self.typing();
        let d = &mut self.drafts[self.page];
        let has_text = !d.other.trim().is_empty();
        if !multi {
            if !on_other {
                return self.choose(self.cursor);
            }
            if !has_text {
                return Step::Continue;
            }
            d.picked.clear();
            d.other_on = true;
            return self.advance();
        }
        d.other_on = has_text;
        if d.picked.is_empty() && !has_text {
            if on_other || self.cursor >= items {
                return Step::Continue;
            }
            // Nothing ticked: Enter takes the row under the cursor.
            self.toggle(self.cursor);
        }
        self.advance()
    }

    fn review_confirm(&mut self) -> Step {
        if self.cursor == 1 {
            return Step::Cancel;
        }
        match self.drafts.iter().position(|d| d.answer().is_empty()) {
            None => Step::Submit,
            Some(unanswered) => {
                self.go_to(unanswered);
                Step::Continue
            }
        }
    }

    /// Pasted text goes to the "Other" row when the cursor is on it.
    pub fn paste(&mut self, text: &str) {
        if self.typing() {
            let d = &mut self.drafts[self.page];
            d.other
                .extend(text.chars().map(|c| if c.is_control() { ' ' } else { c }));
            d.other_on = !d.other.trim().is_empty();
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Step {
        if key.kind == KeyEventKind::Release {
            return Step::Continue;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let rows = self.rows();
        let many = self.questions.len() > 1;
        match key.code {
            KeyCode::Esc => return Step::Cancel,
            KeyCode::Char('c') | KeyCode::Char('d') if ctrl => return Step::Cancel,
            KeyCode::Up => self.cursor = (self.cursor + rows - 1) % rows,
            KeyCode::Down => self.cursor = (self.cursor + 1) % rows,
            KeyCode::Left | KeyCode::BackTab if many && self.page > 0 => self.go_to(self.page - 1),
            KeyCode::Right | KeyCode::Tab if many && !self.reviewing() => self.go_to(self.page + 1),
            KeyCode::Enter if self.reviewing() => return self.review_confirm(),
            KeyCode::Enter => return self.confirm(),
            KeyCode::Backspace if self.typing() => {
                let d = &mut self.drafts[self.page];
                d.other.pop();
                d.other_on = !d.other.trim().is_empty();
            }
            KeyCode::Char(c) if self.typing() && !ctrl => {
                let d = &mut self.drafts[self.page];
                d.other.push(c);
                d.other_on = !d.other.trim().is_empty();
                if !self.questions[self.page].multi {
                    d.picked.clear();
                }
            }
            KeyCode::Char('k') => self.cursor = (self.cursor + rows - 1) % rows,
            KeyCode::Char('j') => self.cursor = (self.cursor + 1) % rows,
            KeyCode::Char(c @ '1'..='9') => {
                let row = c as usize - '1' as usize;
                if row >= rows {
                    return Step::Continue;
                }
                self.cursor = row;
                if self.reviewing() {
                    return self.review_confirm();
                }
                if self.typing() {
                    return Step::Continue;
                }
                if self.questions[self.page].multi {
                    self.toggle(row);
                } else {
                    return self.choose(row);
                }
            }
            KeyCode::Char(' ') if !self.reviewing() => {
                if self.questions[self.page].multi {
                    self.toggle(self.cursor);
                } else {
                    return self.choose(self.cursor);
                }
            }
            _ => {}
        }
        Step::Continue
    }

    /// The lines to draw (markup), at most `width` columns each. `compact` leaves the
    /// option descriptions out (a short terminal).
    pub fn lines(&self, width: usize, compact: bool) -> Vec<String> {
        let width = width.max(20);
        let mut out = vec![String::new()];
        if self.questions.len() > 1 {
            out.push(self.tabs(width));
            out.push(String::new());
        }
        if self.reviewing() {
            self.review_lines(width, &mut out);
        } else {
            self.question_lines(width, compact, &mut out);
        }
        out.push(String::new());
        out.push(format!("[dim]{}[/]", escape(&fit(&self.hint(), width - 1))));
        out
    }

    /// The row of question chips above a set of questions.
    fn tabs(&self, width: usize) -> String {
        let mut line = String::from(" ");
        let mut used = 1;
        let mut chips: Vec<(String, bool)> = self
            .questions
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let mark = if self.drafts[i].answer().is_empty() {
                    '☐'
                } else {
                    '☒'
                };
                let name = if q.header.is_empty() {
                    format!("Question {}", i + 1)
                } else {
                    q.header.clone()
                };
                (format!(" {mark} {name} "), i == self.page)
            })
            .collect();
        chips.push((" ✔ Submit ".into(), self.reviewing()));
        for (text, current) in chips {
            let w = cell_width(&text);
            if used + w + 1 >= width {
                break;
            }
            used += w + 1;
            if current {
                line.push_str(&format!("[black on {ACCENT}]{}[/] ", escape(&text)));
            } else {
                line.push_str(&format!("[dim]{}[/] ", escape(&text)));
            }
        }
        line
    }

    fn question_lines(&self, width: usize, compact: bool, out: &mut Vec<String>) {
        let q = &self.questions[self.page];
        let d = &self.drafts[self.page];
        // The header chip, then the question (wrapped beside it).
        let chip = if q.header.is_empty() || self.questions.len() > 1 {
            String::new()
        } else {
            format!(" {} ", q.header)
        };
        let lead = if chip.is_empty() {
            1
        } else {
            cell_width(&chip) + 2
        };
        let text_width = width.saturating_sub(lead + 1).max(10);
        for (i, part) in wrap(&q.question, text_width).iter().enumerate() {
            if i == 0 && !chip.is_empty() {
                out.push(format!(
                    " [black on {ACCENT}]{}[/] [bold]{}[/]",
                    escape(&chip),
                    escape(part)
                ));
            } else {
                out.push(format!("{}[bold]{}[/]", " ".repeat(lead), escape(part)));
            }
        }
        out.push(String::new());
        for (i, item) in q.items.iter().enumerate() {
            let current = i == self.cursor;
            let ticked = d.picked.contains(&i);
            let pointer = if current { "❯" } else { " " };
            let tick = match (q.multi, ticked) {
                (true, true) => "[x] ",
                (true, false) => "[ ] ",
                _ => "",
            };
            let prefix = format!(" {pointer} {}. {tick}", i + 1);
            // A trailing "(Recommended)" is shown as a tag after the label.
            let (bare, recommended) = recommended_label(&item.label);
            let tag = if recommended { " · Recommended" } else { "" };
            let room = width.saturating_sub(cell_width(&prefix) + 1);
            let (label, tag) = if cell_width(bare) + cell_width(tag) <= room {
                (bare.to_string(), tag)
            } else {
                (fit(&item.label, room), "")
            };
            let style = match (current, ticked) {
                (true, _) => format!("{ACCENT} bold"),
                (false, true) => ACCENT.to_string(),
                _ => String::new(),
            };
            let tag = if tag.is_empty() {
                String::new()
            } else {
                format!("[{ACCENT}]{}[/]", escape(tag))
            };
            out.push(if style.is_empty() {
                format!("{}{}{tag}", escape(&prefix), escape(&label))
            } else {
                format!("[{style}]{}{}[/]{tag}", escape(&prefix), escape(&label))
            });
            if !compact && !item.description.trim().is_empty() {
                let indent = 6 + cell_width(tick);
                for part in wrap(&item.description, width.saturating_sub(indent + 1).max(10)) {
                    out.push(format!("{}[dim]{}[/]", " ".repeat(indent), escape(&part)));
                }
            }
        }
        if q.allow_other {
            let row = q.items.len();
            let current = row == self.cursor;
            let pointer = if current { "❯" } else { " " };
            let tick = match (q.multi, d.other_on) {
                (true, true) => "[x] ",
                (true, false) => "[ ] ",
                _ => "",
            };
            let prefix = format!(" {pointer} {}. {tick}Other: ", row + 1);
            let room = width.saturating_sub(cell_width(&prefix) + 2);
            if current {
                // The end of a long text stays in view while it is typed.
                let shown = fit_end(&d.other, room);
                out.push(format!(
                    "[{ACCENT} bold]{}[/]{}[{ACCENT}]▏[/]",
                    escape(&prefix),
                    escape(&shown)
                ));
            } else if d.other.trim().is_empty() {
                out.push(format!(
                    "{}[dim]{}[/]",
                    escape(&prefix),
                    escape(&fit("type your own answer", room))
                ));
            } else {
                let style = if d.other_on { ACCENT } else { "dim" };
                out.push(format!(
                    "[{style}]{}{}[/]",
                    escape(&prefix),
                    escape(&fit(&d.other, room))
                ));
            }
        }
    }

    fn review_lines(&self, width: usize, out: &mut Vec<String>) {
        out.push(" [bold]Review your answers[/]".to_string());
        out.push(String::new());
        for (q, d) in self.questions.iter().zip(&self.drafts) {
            for part in wrap(&q.question, width.saturating_sub(4)) {
                out.push(format!("   {}", escape(&part)));
            }
            let answer = d.answer();
            if answer.is_empty() {
                out.push("     [yellow]→ not answered yet[/]".to_string());
            } else {
                let text = fit(&answer.text(q), width.saturating_sub(8));
                out.push(format!("     [{ACCENT}]→ {}[/]", escape(&text)));
            }
        }
        out.push(String::new());
        for (i, row) in REVIEW_ROWS.iter().enumerate() {
            out.push(if i == self.cursor {
                format!("[{ACCENT} bold] ❯ {}. {row}[/]", i + 1)
            } else {
                format!("   {}. {row}", i + 1)
            });
        }
    }

    fn hint(&self) -> String {
        let many = self.questions.len() > 1;
        let mut parts: Vec<String> = Vec::new();
        if self.reviewing() {
            parts.push("↑↓ move".into());
            parts.push("enter choose".into());
            parts.push("← back".into());
        } else {
            let q = &self.questions[self.page];
            parts.push("↑↓ move".into());
            if self.typing() {
                parts.push("type your answer".into());
                parts.push("enter confirm".into());
            } else if q.multi {
                parts.push(format!("space or 1-{} tick", self.rows()));
                parts.push("enter confirm".into());
            } else {
                parts.push(format!("1-{} or enter choose", self.rows()));
            }
            if many {
                parts.push("←→ question".into());
            }
        }
        parts.push("esc cancel".into());
        format!(" {}", parts.join(" · "))
    }
}

/// `text` cut to `width` columns (an ellipsis marks the cut).
fn fit(text: &str, width: usize) -> String {
    let text = text.replace(['\r', '\n', '\t'], " ");
    if cell_width(&text) <= width {
        return text;
    }
    let mut out = String::new();
    for c in text.chars() {
        if cell_width(&out) + cell_width(c.encode_utf8(&mut [0; 4])) + 1 > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// The end of `text` that fits `width` columns (an ellipsis marks the cut start).
fn fit_end(text: &str, width: usize) -> String {
    if cell_width(text) <= width {
        return text.to_string();
    }
    let mut tail: Vec<char> = Vec::new();
    let mut used = 1;
    for c in text.chars().rev() {
        let w = cell_width(c.encode_utf8(&mut [0; 4]));
        if used + w > width {
            break;
        }
        used += w;
        tail.push(c);
    }
    std::iter::once('…').chain(tail.into_iter().rev()).collect()
}

/// `text` wrapped at spaces to `width` columns (a longer word is cut).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let word = fit(word, width);
        if !line.is_empty() && cell_width(&line) + 1 + cell_width(&word) > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Whether a picker can be shown: stdin and the console are a terminal.
pub fn available(console: &Console) -> bool {
    prompt::interactive() && console.is_terminal()
}

/// Ask `questions` on the terminal: one answer each, or `None` when the user cancelled (Esc,
/// Ctrl+C) or there is no terminal ([`available`]). The picker is cleared afterwards.
/// Blocks the calling thread (call it through `spawn_blocking` / `block_in_place`).
pub fn run(console: &Console, questions: &[PickQuestion]) -> Option<Vec<PickAnswer>> {
    if questions.is_empty() || questions.iter().any(|q| q.items.is_empty()) {
        return None;
    }
    if !available(console) {
        return None;
    }
    let mut picker = Picker::new(questions.to_vec());
    let _raw = prompt::RawGuard::enable();
    let mut drawn = 0usize;
    // Each line is cleared and rewritten in place (never "erase to the end of the screen",
    // which would take the bottom panel with it).
    let paint = |lines: &[String], drawn: &mut usize| {
        let mut s = String::new();
        if *drawn > 1 {
            s.push_str(&format!("\x1b[{}A", *drawn - 1));
        }
        let rows = lines.len().max(*drawn);
        for row in 0..rows {
            if row > 0 {
                s.push_str("\r\n");
            }
            s.push_str("\r\x1b[2K");
            if let Some(line) = lines.get(row) {
                s.push_str(&super::markup::render(line, console.is_ansi()));
            }
        }
        // Back to the last line that holds text (the top line when there is none).
        let last = lines.len().max(1);
        if rows > last {
            s.push_str(&format!("\x1b[{}A", rows - last));
        }
        s.push('\r');
        console.raw(&s);
        *drawn = lines.len();
    };
    let draw = |picker: &Picker, drawn: &mut usize| {
        let width = console.width();
        // The lines must fit above the bottom panel, or moving back up would miss the top.
        let room = console.height().saturating_sub(8).max(6);
        let mut lines = picker.lines(width, false);
        if lines.len() > room {
            lines = picker.lines(width, true);
        }
        lines.truncate(room);
        paint(&lines, drawn);
    };
    console.raw("\x1b[?25l");
    draw(&picker, &mut drawn);
    let result = loop {
        let step = match crossterm::event::read() {
            Err(_) => Step::Cancel,
            // A key going up changes nothing: no repaint.
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Release => continue,
            Ok(Event::Key(key)) => picker.key(key),
            Ok(Event::Paste(text)) => {
                picker.paste(&text);
                Step::Continue
            }
            Ok(Event::Resize(..)) => Step::Continue,
            Ok(_) => continue,
        };
        match step {
            Step::Continue => draw(&picker, &mut drawn),
            Step::Submit => break Some(picker.answers()),
            Step::Cancel => break None,
        }
    };
    paint(&[], &mut drawn);
    console.raw("\x1b[?25h");
    result
}

/// One plain choice with the same picker (no "Other"): the index of the chosen item, or
/// `None` when cancelled or without a terminal.
pub fn pick_one(console: &Console, question: &str, items: &[PickItem]) -> Option<usize> {
    let q = PickQuestion {
        header: String::new(),
        question: question.to_string(),
        items: items.to_vec(),
        multi: false,
        allow_other: false,
    };
    run(console, &[q])?.first()?.picked.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::markup::remove;

    fn q(header: &str, question: &str, labels: &[&str], multi: bool) -> PickQuestion {
        PickQuestion {
            header: header.into(),
            question: question.into(),
            items: labels
                .iter()
                .map(|l| PickItem::new(*l, format!("about {l}")))
                .collect(),
            multi,
            allow_other: true,
        }
    }

    fn press(p: &mut Picker, code: KeyCode) -> Step {
        p.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(p: &mut Picker, text: &str) {
        for c in text.chars() {
            assert_eq!(press(p, KeyCode::Char(c)), Step::Continue);
        }
    }

    fn screen(p: &Picker) -> String {
        p.lines(80, false)
            .iter()
            .map(|l| remove(l))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn one_question_enter_takes_the_row_under_the_cursor() {
        let mut p = Picker::new(vec![q("Colour", "Which colour?", &["Red", "Blue"], false)]);
        assert_eq!(press(&mut p, KeyCode::Down), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Submit);
        let a = p.answers();
        assert_eq!(a[0].picked, vec![1]);
        assert_eq!(a[0].text(&p.questions[0]), "Blue");
    }

    #[test]
    fn a_number_key_chooses_at_once() {
        let mut p = Picker::new(vec![q("", "Which colour?", &["Red", "Blue"], false)]);
        assert_eq!(press(&mut p, KeyCode::Char('2')), Step::Submit);
        assert_eq!(p.answers()[0].picked, vec![1]);
        // A number past the rows does nothing.
        let mut p = Picker::new(vec![q("", "Which colour?", &["Red", "Blue"], false)]);
        assert_eq!(press(&mut p, KeyCode::Char('9')), Step::Continue);
        assert!(p.answers()[0].is_empty());
    }

    #[test]
    fn esc_and_ctrl_c_cancel() {
        let mut p = Picker::new(vec![q("", "Which colour?", &["Red", "Blue"], false)]);
        assert_eq!(press(&mut p, KeyCode::Esc), Step::Cancel);
        let mut p = Picker::new(vec![q("", "Which colour?", &["Red", "Blue"], false)]);
        assert_eq!(
            p.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Step::Cancel
        );
    }

    #[test]
    fn other_takes_typed_text_including_digits_and_j_k() {
        let mut p = Picker::new(vec![q("", "Which colour?", &["Red", "Blue"], false)]);
        // The third row is "Other"; 3 moves there without answering.
        assert_eq!(press(&mut p, KeyCode::Char('3')), Step::Continue);
        // Enter with nothing typed stays.
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Continue);
        type_text(&mut p, "jade 12k");
        assert_eq!(press(&mut p, KeyCode::Backspace), Step::Continue);
        assert!(screen(&p).contains("3. Other: jade 12▏"));
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Submit);
        let a = &p.answers()[0];
        assert!(a.picked.is_empty());
        assert_eq!(a.other.as_deref(), Some("jade 12"));
        assert_eq!(a.text(&p.questions[0]), "jade 12");
    }

    #[test]
    fn multi_select_ticks_with_space_and_numbers_and_joins_the_answer() {
        let mut p = Picker::new(vec![q(
            "Toppings",
            "Which toppings?",
            &["Ham", "Olives", "Corn"],
            true,
        )]);
        assert_eq!(press(&mut p, KeyCode::Char('3')), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Up), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Up), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Char(' ')), Step::Continue);
        assert!(screen(&p).contains("❯ 1. [x] Ham"));
        assert!(screen(&p).contains("2. [ ] Olives"));
        // Ticking again unticks.
        assert_eq!(press(&mut p, KeyCode::Char('3')), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Char('3')), Step::Continue);
        // Typed text on "Other" is added to the ticks.
        assert_eq!(press(&mut p, KeyCode::Char('4')), Step::Continue);
        type_text(&mut p, "extra cheese");
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Submit);
        let a = &p.answers()[0];
        assert_eq!(a.picked, vec![0, 2]);
        assert_eq!(a.text(&p.questions[0]), "Ham, Corn, extra cheese");
    }

    #[test]
    fn multi_select_enter_with_nothing_ticked_takes_the_current_row() {
        let mut p = Picker::new(vec![q("", "Which?", &["A", "B"], true)]);
        assert_eq!(press(&mut p, KeyCode::Down), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Submit);
        assert_eq!(p.answers()[0].picked, vec![1]);
    }

    #[test]
    fn several_questions_step_through_a_review_before_submitting() {
        let mut p = Picker::new(vec![
            q("Colour", "Which colour?", &["Red", "Blue"], false),
            q("Size", "Which size?", &["Small", "Large"], false),
        ]);
        assert!(screen(&p).contains("☐ Colour"));
        assert_eq!(press(&mut p, KeyCode::Char('1')), Step::Continue);
        assert!(screen(&p).contains("Which size?"));
        assert!(screen(&p).contains("☒ Colour"));
        assert_eq!(press(&mut p, KeyCode::Char('2')), Step::Continue);
        let review = screen(&p);
        assert!(review.contains("Review your answers"));
        assert!(review.contains("→ Red"));
        assert!(review.contains("→ Large"));
        // Back to change the second answer, then submit.
        assert_eq!(press(&mut p, KeyCode::Left), Step::Continue);
        assert!(screen(&p).contains("Which size?"));
        assert_eq!(press(&mut p, KeyCode::Char('1')), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Submit);
        let a = p.answers();
        assert_eq!(
            (a[0].picked.clone(), a[1].picked.clone()),
            (vec![0], vec![0])
        );
    }

    #[test]
    fn review_sends_you_back_to_an_unanswered_question_and_can_cancel() {
        let mut p = Picker::new(vec![
            q("Colour", "Which colour?", &["Red", "Blue"], false),
            q("Size", "Which size?", &["Small", "Large"], false),
        ]);
        // Skip both with Tab.
        assert_eq!(press(&mut p, KeyCode::Tab), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Tab), Step::Continue);
        assert!(screen(&p).contains("not answered yet"));
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Continue);
        assert!(screen(&p).contains("Which colour?"));
        assert_eq!(press(&mut p, KeyCode::Char('2')), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Char('2')), Step::Continue);
        // "Cancel" on the review page.
        assert_eq!(press(&mut p, KeyCode::Down), Step::Continue);
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Cancel);
    }

    #[test]
    fn lines_fit_the_width_and_show_header_question_and_descriptions() {
        let long = "word ".repeat(40);
        let mut question = q("Approach", &long, &["Fast", "Safe"], false);
        question.items[0].description = long.clone();
        let p = Picker::new(vec![question]);
        for width in [40usize, 80, 120] {
            for line in p.lines(width, false) {
                assert!(cell_width(&remove(&line)) <= width, "{line:?}");
            }
        }
        let text = screen(&p);
        assert!(text.contains(" Approach  word word"));
        assert!(text.contains("❯ 1. Fast"));
        assert!(text.contains("  2. Safe"));
        assert!(text.contains("about Safe"));
        assert!(text.contains("3. Other: type your own answer"));
        assert!(text.contains("esc cancel"));
        // A recommended option: the suffix becomes a tag after the label.
        let rec = Picker::new(vec![q(
            "",
            "Which?",
            &["Tabs (Recommended)", "Spaces"],
            false,
        )]);
        let text = screen(&rec);
        assert!(text.contains("1. Tabs · Recommended"), "{text}");
        assert!(!text.contains("1. Tabs (Recommended)"), "{text}");
        assert_eq!(recommended_label("(Recommended)"), ("(Recommended)", false));
        // Compact: no descriptions.
        let compact: Vec<String> = p.lines(80, true).iter().map(|l| remove(l)).collect();
        assert!(!compact.join("\n").contains("about Safe"));
    }

    #[test]
    fn without_a_terminal_nothing_is_asked() {
        let (console, _buf) = Console::buffer();
        assert!(run(&console, &[q("", "Which?", &["A", "B"], false)]).is_none());
        assert!(pick_one(&console, "Which?", &[PickItem::new("A", "")]).is_none());
    }

    #[test]
    fn paste_goes_to_the_other_row_only() {
        let mut p = Picker::new(vec![q("", "Which?", &["A", "B"], false)]);
        p.paste("ignored");
        assert!(p.answers()[0].is_empty());
        assert_eq!(press(&mut p, KeyCode::Char('3')), Step::Continue);
        p.paste("two\nlines");
        assert_eq!(press(&mut p, KeyCode::Enter), Step::Submit);
        assert_eq!(p.answers()[0].other.as_deref(), Some("two lines"));
    }
}

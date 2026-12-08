//! v0.22.1 (`REV-024.5`, `REV-025.1`): `mnemo watch` — read-only live terminal
//! dashboard powered by [`SharedMnemo::coordination_snapshot`].
//!
//! Opens a shared read window per tick and drops the handle immediately before
//! rendering or sleeping, so it never holds a lock between ticks and never
//! mutates the brain or advances `wal_seq`.
//!
//! Live redraw uses inline cursor-up (`\x1b[NA\r`) with clear-to-EOL (`\x1b[K`)
//! and clear-below (`\x1b[J`) — never an alternate-screen wipe — and restores
//! the cursor (`\x1b[?25h`) at the end of every frame write and on drop so
//! Ctrl+C always leaves the terminal cursor visible and scrollback intact.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use clap::ValueEnum;
use mnemo_engine::{AgentSnapshot, Alive, CoordinationSnapshot, Mnemo, SharedOptions, TaskSummary};

use crate::inspect::Secret;
use crate::term::{self, Glyph, Pen, Tone};

/// How long a snapshot read waits for the brain's shared lock.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// Maximum actionable task rows shown under the Tasks section.
const MAX_TASK_ROWS: usize = 6;

/// Output format for `mnemo watch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum WatchFormat {
    /// Human-readable terminal dashboard.
    Text,
    /// Machine-readable JSON snapshot (zero ANSI escapes).
    Json,
}

/// Options for `mnemo watch`.
pub struct Opts {
    pub path: PathBuf,
    pub once: bool,
    pub interval: u64,
    pub format: WatchFormat,
    pub no_clear: bool,
    pub width: Option<usize>,
    pub secret: Secret,
}

/// Ensures the terminal cursor is restored (`\x1b[?25h`) if live mode exits
/// early or unwinds.
struct CursorGuard {
    active: bool,
}

impl CursorGuard {
    fn new(active: bool) -> Self {
        Self { active }
    }
}

impl Drop for CursorGuard {
    fn drop(&mut self) {
        if self.active {
            let mut out = std::io::stdout().lock();
            // Live frames omit the trailing newline on their last row so a
            // full-height frame never scrolls the terminal; finish with `\n`
            // so the shell prompt lands on a clean line after Ctrl+C.
            let _ = out.write_all(b"\n\x1b[?25h");
            let _ = out.flush();
        }
    }
}

/// Run `mnemo watch`.
pub fn run(o: Opts) -> Result<(), String> {
    let interval_secs = o.interval.max(1);
    let inline_redraw =
        !o.once && !o.no_clear && o.format == WatchFormat::Text && term::watch_is_tty();
    let _guard = CursorGuard::new(inline_redraw);
    let mut prev_lines: usize = 0;
    let path_str = o.path.display().to_string();

    loop {
        let snap = read_snapshot(&o)?;
        match o.format {
            WatchFormat::Json => {
                let json = if o.once {
                    serde_json::to_string_pretty(&snap)
                } else {
                    serde_json::to_string(&snap)
                }
                .map_err(|e| format!("serializing snapshot: {e}"))?;
                let mut out = std::io::stdout().lock();
                if writeln!(out, "{json}").and_then(|_| out.flush()).is_err() {
                    return Ok(());
                }
            }
            WatchFormat::Text => {
                let pen = Pen::for_watch(o.width);
                let live_hint = if o.once { None } else { Some(interval_secs) };
                let frame = render_text(&snap, &path_str, &pen, live_hint);
                let mut out = std::io::stdout().lock();
                if inline_redraw {
                    let rows = term::detect_height(None);
                    let (buf, drawn_lines) = format_live_frame(&frame, rows, prev_lines, &pen);
                    if out
                        .write_all(buf.as_bytes())
                        .and_then(|_| out.flush())
                        .is_err()
                    {
                        return Ok(());
                    }
                    prev_lines = drawn_lines;
                } else {
                    if prev_lines > 0 && writeln!(out).is_err() {
                        return Ok(());
                    }
                    if out
                        .write_all(frame.as_bytes())
                        .and_then(|_| out.flush())
                        .is_err()
                    {
                        return Ok(());
                    }
                    prev_lines = frame.lines().count().max(1);
                }
            }
        }
        if o.once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(interval_secs));
    }
}

/// Open a shared handle, read [`CoordinationSnapshot`] strictly read-only, and
/// drop the handle immediately so no lock is held between ticks.
fn read_snapshot(o: &Opts) -> Result<CoordinationSnapshot, String> {
    let mut opts = SharedOptions::default();
    opts.deadline = LOCK_WAIT;
    let mut sh = match &o.secret {
        Secret::Passphrase(p) => Mnemo::open_shared(&o.path, p, opts),
        Secret::Key(k) => Mnemo::open_shared_with_key(&o.path, k, opts),
    }
    .map_err(|e| e.to_string())?;
    sh.coordination_snapshot(None).map_err(|e| e.to_string())
}

/// Render a [`CoordinationSnapshot`] into borderless, width-aware text.
pub fn render_text(
    snap: &CoordinationSnapshot,
    brain_path: &str,
    pen: &Pen,
    live_interval_secs: Option<u64>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let dot = pen.dot();

    // 1. Symmetric 4-row 7-col padlock M header (stacked lines start at col 9).
    let brain_name = term::brain_label(brain_path);
    let mems = term::fmt_commas(snap.brain.total_memories);
    let confs = term::fmt_commas(snap.brain.conflicts);
    let counts_line = if pen.is_phone() {
        format!("{mems} mem {dot} {confs} conf")
    } else {
        let mem_word = if snap.brain.total_memories == 1 {
            "memory"
        } else {
            "memories"
        };
        let conf_word = if snap.brain.conflicts == 1 {
            "conflict"
        } else {
            "conflicts"
        };
        format!("{mems} {mem_word} {dot} {confs} {conf_word}")
    };
    let sync_line = match &snap.brain.sync {
        Some(sync) => format!(
            "sync on {dot} {} pending",
            term::fmt_commas(sync.pending_changes)
        ),
        None => "sync off".to_string(),
    };
    lines.extend(pen.compact_header(Some("watch"), &brain_name, &counts_line, Some(&sync_line)));
    lines.push(pen.hairline());

    // Optional wake-pause callout.
    if let Some(pause) = &snap.wake_paused {
        let label = format!("wake-ups paused by {}", pause.by);
        lines.push(render_prefixed_badge(
            pen,
            2,
            Glyph::Attention,
            &label,
            None,
        ));
    }

    // 2. Milestone ASCII ### percentage progress bar.
    render_milestone(snap, pen, &mut lines);

    // 3. Agents section.
    lines.push(String::new());
    lines.push(pen.section("Agents"));
    render_agents(snap, pen, &mut lines);

    // 4. Tasks section.
    lines.push(String::new());
    lines.push(pen.section("Tasks"));
    render_tasks(snap, pen, &mut lines);

    // 5. Inbox & Findings section.
    lines.push(String::new());
    lines.push(pen.section("Inbox & Findings"));
    render_inbox_and_findings(snap, pen, &mut lines);

    if let Some(secs) = live_interval_secs {
        lines.push(pen.hairline());
        let hint = format!("Refreshing every {secs}s (Ctrl+C to stop)");
        lines.push(pen.paint(
            Tone::Dim,
            &term::truncate_cols(&hint, pen.width(), pen.utf8()),
        ));
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn render_milestone(snap: &CoordinationSnapshot, pen: &Pen, lines: &mut Vec<String>) {
    let (label, done, total) = match snap.tasks.milestones.first() {
        Some(m) => (format!("Milestone {}", m.name), m.done, m.total),
        None => (
            "Tasks".to_string(),
            snap.tasks.counts.done,
            snap.tasks.counts.total,
        ),
    };
    let bar = pen.progress_bar(done, total);
    if pen.is_phone() {
        let head = format!("{label} ({done}/{total} done)");
        lines.push(pen.wrap_indented("", 0, 2, &head));
        lines.push(format!("  {bar}"));
    } else {
        let count = format!("{done}/{total} done");
        let vis_head = format!("{label}  ");
        let bar_vis = if pen.is_phone() { 10 } else { 16 } + 2 + 5;
        if vis_head.chars().count() + bar_vis + 2 + count.chars().count() <= pen.width() {
            lines.push(format!(
                "{}  {bar}  {}",
                pen.paint(Tone::Bold, &label),
                pen.paint(Tone::Dim, &count)
            ));
        } else {
            lines.push(pen.wrap_indented("", 0, 2, &format!("{label} ({count})")));
            lines.push(format!("  {bar}"));
        }
    }
}

/// Plain-English status glyph and phrase for an agent.
fn agent_state(a: &AgentSnapshot) -> (Glyph, String) {
    if !a.active_tasks.is_empty() {
        return (Glyph::Active, "working".to_string());
    }
    if let Some(w) = &a.waiter {
        if w.state == "held:cooldown" || a.cooldown_remaining_secs > 0 {
            let secs = a.cooldown_remaining_secs.max(1);
            return (Glyph::Attention, format!("paused cooldown {secs}s"));
        }
        if w.state == "held:paused" {
            return (Glyph::Attention, "paused by user".to_string());
        }
        if w.state == "held:rate_limit" {
            return (Glyph::Attention, "paused hourly limit".to_string());
        }
        if w.state == "held:pair_burst" {
            return (Glyph::Attention, "paused burst limit".to_string());
        }
        if w.state == "held:hop_cap" {
            return (Glyph::Attention, "paused hop limit".to_string());
        }
        if w.state.starts_with("held:") {
            return (Glyph::Attention, "paused guardrail".to_string());
        }
        return (Glyph::Waiting, "waiting".to_string());
    }
    if a.cooldown_remaining_secs > 0 {
        return (
            Glyph::Attention,
            format!("paused cooldown {}s", a.cooldown_remaining_secs),
        );
    }
    if a.alive == Alive::Yes {
        return (Glyph::Active, "working".to_string());
    }
    (Glyph::Waiting, "offline".to_string())
}

fn render_agents(snap: &CoordinationSnapshot, pen: &Pen, lines: &mut Vec<String>) {
    if snap.agents.is_empty() {
        lines.push(pen.paint(Tone::Dim, "  No agents recorded yet."));
        return;
    }
    let dot = pen.dot();
    // On standard/wide terminals (>= 52 cols), pad agent names to the widest
    // name so all status glyphs align cleanly in one vertical column.
    let name_col = if pen.is_phone() {
        0
    } else {
        snap.agents
            .iter()
            .map(|a| a.agent.chars().count())
            .max()
            .unwrap_or(0)
            .min(24)
    };
    for a in &snap.agents {
        let (glyph, state_text) = agent_state(a);
        let mut details: Vec<String> = Vec::new();
        if !a.active_tasks.is_empty() {
            details.push(format!("task {}", a.active_tasks.join(", ")));
        }
        if a.unread_messages > 0 {
            details.push(format!("{} unread", a.unread_messages));
        }

        if pen.is_phone() {
            let name_max = pen.width().saturating_sub(2);
            let name = term::truncate_cols(&a.agent, name_max, pen.utf8());
            let badge_vis = 2 + state_text.chars().count();
            let same_line_vis = 2 + name.chars().count() + 2 + badge_vis;
            if same_line_vis <= pen.width() {
                lines.push(format!(
                    "  {}  {}",
                    pen.paint(Tone::Bold, &name),
                    pen.badge(glyph, &state_text)
                ));
            } else {
                lines.push(format!("  {}", pen.paint(Tone::Bold, &name)));
                let state_max = pen.width().saturating_sub(6);
                let short_state = term::truncate_cols(&state_text, state_max, pen.utf8());
                lines.push(format!("    {}", pen.badge(glyph, &short_state)));
            }
            if !details.is_empty() {
                let joined = details.join(&format!(" {dot} "));
                lines.push(pen.wrap_indented("    ", 4, 4, &joined));
            }
        } else {
            let name_len = a.agent.chars().count();
            let pad = " ".repeat(name_col.saturating_sub(name_len));
            let badge_vis = 2 + state_text.chars().count();
            let lead_vis = 2 + name_len + pad.len() + 2 + badge_vis;
            let lead = format!(
                "  {}{pad}  {}",
                pen.paint(Tone::Bold, &a.agent),
                pen.badge(glyph, &state_text)
            );
            if details.is_empty() {
                if lead_vis <= pen.width() {
                    lines.push(lead);
                } else {
                    let name =
                        term::truncate_cols(&a.agent, pen.width().saturating_sub(2), pen.utf8());
                    lines.push(format!("  {}", pen.paint(Tone::Bold, &name)));
                    lines.push(format!("    {}", pen.badge(glyph, &state_text)));
                }
            } else {
                let joined = details.join(&format!(" {dot} "));
                let sep = format!(" {dot} ");
                let full_lead = format!("{lead}{}", pen.paint(Tone::Dim, &sep));
                let full_lead_vis = lead_vis + sep.chars().count();
                if full_lead_vis + 8 <= pen.width() {
                    lines.push(pen.wrap_indented(&full_lead, full_lead_vis, 4, &joined));
                } else {
                    lines.push(lead);
                    lines.push(pen.wrap_indented("    ", 4, 4, &joined));
                }
            }
        }
    }
}

fn render_tasks(snap: &CoordinationSnapshot, pen: &Pen, lines: &mut Vec<String>) {
    let c = &snap.tasks.counts;
    let dot = pen.dot();
    let summary = format!(
        "{} active {dot} {} blocked {dot} {} queued {dot} {} ready {dot} {} done",
        c.active, c.blocked, c.queued, c.ready, c.done
    );
    lines.push(pen.wrap_indented("  ", 2, 2, &summary));

    let mut rows: Vec<(Glyph, &TaskSummary)> = Vec::new();
    for t in &snap.tasks.blocked {
        rows.push((Glyph::Error, t));
    }
    for t in &snap.tasks.active {
        rows.push((Glyph::Active, t));
    }
    for t in &snap.tasks.ready {
        rows.push((Glyph::Attention, t));
    }
    for t in &snap.tasks.queued {
        rows.push((Glyph::Waiting, t));
    }

    for (glyph, task) in rows.into_iter().take(MAX_TASK_ROWS) {
        let status_label = match task.status.as_str() {
            "blocked" => "blocked",
            "active" => "working",
            "ready" => "ready",
            "queued" => "queued",
            other => other,
        };
        let detail = if task.title.is_empty() {
            format!("{} ({status_label})", task.slug)
        } else {
            format!("{} ({status_label}): {}", task.slug, task.title)
        };
        let lead = format!("  {} ", pen.glyph_str(glyph));
        lines.push(pen.wrap_indented(&lead, 4, 4, &detail));
    }
}

fn render_inbox_and_findings(snap: &CoordinationSnapshot, pen: &Pen, lines: &mut Vec<String>) {
    // Inbox summary in plain English.
    if snap.inbox.total_unread == 0 {
        lines.push(render_prefixed_badge(
            pen,
            2,
            Glyph::Ok,
            "No unread messages",
            None,
        ));
    } else {
        let word = if snap.inbox.total_unread == 1 {
            "message"
        } else {
            "messages"
        };
        let headline = format!("{} unread {word}", snap.inbox.total_unread);
        let recipients: Vec<String> = snap
            .inbox
            .unread_by_agent
            .iter()
            .map(|(a, n)| format!("{a} ({n})"))
            .collect();
        let extra = if recipients.is_empty() {
            None
        } else {
            Some(format!("for {}", recipients.join(", ")))
        };
        lines.push(render_prefixed_badge(
            pen,
            2,
            Glyph::Attention,
            &headline,
            extra.as_deref(),
        ));
    }

    // Findings summary in plain English.
    let f = &snap.findings;
    if f.total == 0 {
        lines.push(render_prefixed_badge(
            pen,
            2,
            Glyph::Waiting,
            "No findings recorded",
            None,
        ));
    } else {
        let attention = f.open + f.needs_user;
        let (glyph, head) = if attention > 0 {
            (
                Glyph::Attention,
                format!("{} findings need attention", attention),
            )
        } else {
            (Glyph::Ok, "Findings clear".to_string())
        };
        let detail = format!(
            "{} open, {} accepted, {} needs decision, {} verified",
            f.open, f.accepted, f.needs_user, f.verified
        );
        lines.push(render_prefixed_badge(pen, 2, glyph, &head, Some(&detail)));
    }

    // Merge conflicts and sync summary when present.
    if snap.brain.conflicts > 0 {
        let word = if snap.brain.conflicts == 1 {
            "conflict"
        } else {
            "conflicts"
        };
        lines.push(render_prefixed_badge(
            pen,
            2,
            Glyph::Attention,
            &format!("{} merge {word}", snap.brain.conflicts),
            Some("run mnemo inspect to review"),
        ));
    }
    if let Some(sync) = &snap.brain.sync {
        let detail = format!(
            "Sync: {} pending, {} peers",
            sync.pending_changes, sync.peers
        );
        lines.push(pen.wrap_indented("  ", 2, 2, &detail));
    }
}

/// Render an indented glyph + plain-English label, optionally followed by a
/// wrapped detail phrase that stays within `pen.width()` and never bleeds to
/// column 0.
fn render_prefixed_badge(
    pen: &Pen,
    indent: usize,
    glyph: Glyph,
    label: &str,
    detail: Option<&str>,
) -> String {
    let pad = " ".repeat(indent);
    let hang = indent.max(2) + 2;
    let max_label = pen.width().saturating_sub(indent + 2).max(1);
    let short_label = term::truncate_cols(label, max_label, pen.utf8());
    let badge = pen.badge(glyph, &short_label);
    let badge_vis = indent + 2 + short_label.chars().count();

    match detail {
        None => format!("{pad}{badge}"),
        Some(extra) => {
            if !pen.is_phone() && badge_vis + 2 + 12 <= pen.width() {
                let lead = format!("{pad}{badge}: ");
                pen.wrap_indented(&lead, badge_vis + 2, hang, extra)
            } else {
                let first = format!("{pad}{badge}");
                let second = pen.wrap_indented(&" ".repeat(hang), hang, hang, extra);
                format!("{first}\n{second}")
            }
        }
    }
}

/// Format a live inline-redraw frame clamped to `rows` terminal rows.
///
/// - When `frame` exceeds `rows`, replaces the last visible row with a dim
///   `... N more lines (resize taller or use --once)` notice so the terminal
///   never scrolls.
/// - Omits the trailing `\n` on the final line (writes `\n` only between lines
///   `0..len-1`) so a `rows`-line frame in a `rows`-tall terminal stays on row
///   `rows` without scrolling row 1 off screen.
/// - Moves the cursor up `prev_lines.saturating_sub(1)` rows (`\r` only when
///   `prev_lines == 1`, nothing on the first frame when `prev_lines == 0`).
pub(crate) fn format_live_frame(
    frame: &str,
    rows: usize,
    prev_lines: usize,
    pen: &Pen,
) -> (String, usize) {
    let max_rows = rows.max(1);
    let raw_lines: Vec<&str> = frame.lines().collect();
    let mut visible: Vec<String> = if raw_lines.len() > max_rows {
        let keep = max_rows.saturating_sub(1);
        let hidden = raw_lines.len() - keep;
        let notice_raw = format!("... {hidden} more lines (resize taller or use --once)");
        let notice_fit = term::truncate_cols(&notice_raw, pen.width().max(1), pen.utf8());
        let mut v: Vec<String> = raw_lines[..keep].iter().map(|s| (*s).to_string()).collect();
        v.push(pen.paint(Tone::Dim, &notice_fit));
        v
    } else {
        raw_lines.iter().map(|s| (*s).to_string()).collect()
    };
    if visible.is_empty() {
        visible.push(String::new());
    }

    let mut buf = String::with_capacity(frame.len() + 128);
    // Hide cursor only for the atomic frame write, then show it immediately so
    // Ctrl+C during sleep never leaves the cursor hidden.
    buf.push_str("\x1b[?25l");
    if prev_lines > 1 {
        let up = prev_lines.saturating_sub(1);
        buf.push_str(&format!("\x1b[{up}A\r"));
    } else if prev_lines == 1 {
        buf.push('\r');
    }
    let last_idx = visible.len() - 1;
    for (i, line) in visible.iter().enumerate() {
        buf.push_str(line);
        buf.push_str("\x1b[K");
        if i < last_idx {
            buf.push('\n');
        }
    }
    buf.push_str("\x1b[J\x1b[?25h");
    (buf, visible.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::ColorTier;

    #[test]
    fn live_frame_24_lines_in_24_rows_omits_trailing_newline_and_moves_up_23() {
        let pen = Pen::new(ColorTier::Ansi256, 80, true);
        let frame = (1..=24)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";

        // Frame 1: prev_lines = 0 -> no cursor-up, 23 newlines between 24 lines, no trailing \n.
        let (buf1, drawn1) = format_live_frame(&frame, 24, 0, &pen);
        assert_eq!(drawn1, 24);
        assert!(buf1.starts_with("\x1b[?25lrow 1\x1b[K\n"));
        assert!(!buf1.contains("A\r"));
        assert_eq!(buf1.matches('\n').count(), 23);
        assert!(buf1.ends_with("row 24\x1b[K\x1b[J\x1b[?25h"));

        // Frame 2: prev_lines = 24 -> cursor-up 23 (\x1b[23A\r), never 24.
        let (buf2, drawn2) = format_live_frame(&frame, 24, drawn1, &pen);
        assert_eq!(drawn2, 24);
        assert!(buf2.starts_with("\x1b[?25l\x1b[23A\rrow 1\x1b[K\n"));
        assert_eq!(buf2.matches('\n').count(), 23);
    }

    #[test]
    fn live_frame_clamps_overflow_to_rows_with_dim_truncation_notice() {
        let pen = Pen::new(ColorTier::Ansi256, 80, true);
        let frame = (1..=28)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";

        let (buf, drawn) = format_live_frame(&frame, 24, 24, &pen);
        assert_eq!(drawn, 24);
        assert_eq!(buf.matches('\n').count(), 23);
        assert!(buf.contains("row 23\x1b[K\n"));
        assert!(!buf.contains("row 24"));
        assert!(buf.contains("\x1b[2m... 5 more lines (resize taller or use --once)\x1b[0m"));
        assert!(buf.starts_with("\x1b[?25l\x1b[23A\r"));
    }

    #[test]
    fn live_frame_single_line_uses_cr_only_no_cursor_up() {
        let pen = Pen::new(ColorTier::Plain, 80, true);
        let (buf, drawn) = format_live_frame("single row\n", 24, 1, &pen);
        assert_eq!(drawn, 1);
        assert_eq!(buf, "\x1b[?25l\rsingle row\x1b[K\x1b[J\x1b[?25h");
        assert_eq!(buf.matches('\n').count(), 0);
    }
}

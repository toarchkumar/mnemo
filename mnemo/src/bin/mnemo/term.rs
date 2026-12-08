//! v0.22.1 (`REV-025.1`): shared emnemo Terminal UI Design System.
//!
//! Lightweight, dependency-free (zero `ratatui`/`crossterm`) styling and
//! mobile-safe layout helpers shared by `mnemo watch`, `mnemo onboard`, and
//! interactive TTY headers on `mnemo about` and `mnemo sync status`.
//!
//! Design rules (locked in `docs/brand.md` -> Terminal CLI):
//! - 3-tier color downgrade: TrueColor (`COLORTERM=truecolor|24bit`) ->
//!   256-color (`TERM=*256color*` / `Apple_Terminal`) -> 16-color -> plain
//!   (`NO_COLOR` non-empty, `TERM=dumb`, non-TTY, or `--format json`).
//! - Never hardcode white or black body ink: primary copy uses default terminal
//!   foreground, secondary copy uses ANSI dim (`\x1b[2m`).
//! - Borderless layout: zero outer boxes, hairline rule clamped to max 88 cols,
//!   responsive breakpoints `<52` (phone), `52..=99` (standard), `>=100`
//!   (capped at 88), hanging indent never bleeding to column 0.
//! - Compact 7-col sealed-file `M` ASCII mark beside stacked `emnemo` / brain /
//!   counts (`<= 28` cols total), strictly omitted on pipes, `--format json`,
//!   hooks, and `mnemo boot`.

use std::io::IsTerminal;
use std::path::Path;

/// Maximum readable content width on wide terminals.
pub const MAX_WIDTH: usize = 88;
/// Breakpoint below which compact phone layout is active (`< 52` columns).
pub const PHONE_BREAKPOINT: usize = 52;
/// Visible width of the 7-column sealed-file `M` padlock mark plus 2-space gap.
const MARK_COL_WIDTH: usize = 9;

/// Format a non-negative integer with thousands commas (`43048` -> `"43,048"`).
pub fn fmt_commas(n: usize) -> String {
    let s = n.to_string();
    let len = s.len();
    if len <= 3 {
        return s;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Color capability tier detected from the environment and TTY state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorTier {
    /// No ANSI escapes (`NO_COLOR`, `TERM=dumb`, non-TTY, or JSON output).
    Plain,
    /// Basic 16-color ANSI SGR codes (`36`, `33`, `31`, `2`).
    Ansi16,
    /// 256-color indexed SGR codes (`38;5;37`, `38;5;79`, `38;5;215`, `38;5;167`).
    Ansi256,
    /// 24-bit TrueColor SGR codes (`38;2;R;G;B`).
    TrueColor,
}

impl ColorTier {
    /// Detect color tier for a surface. Non-TTY surfaces always get `Plain`.
    pub fn detect(is_tty: bool) -> Self {
        if !is_tty {
            return Self::Plain;
        }
        Self::detect_for_env()
    }

    /// Detect color tier from environment variables (assuming a terminal or
    /// explicit interactive render). Respects `NO_COLOR` and `TERM=dumb`.
    pub fn detect_for_env() -> Self {
        if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            return Self::Plain;
        }
        let term = std::env::var("TERM").unwrap_or_default();
        if term.eq_ignore_ascii_case("dumb") {
            return Self::Plain;
        }
        if let Ok(ct) = std::env::var("COLORTERM") {
            let ct = ct.to_ascii_lowercase();
            if ct == "truecolor" || ct == "24bit" {
                return Self::TrueColor;
            }
        }
        if term.to_ascii_lowercase().contains("256color")
            || std::env::var("TERM_PROGRAM").is_ok_and(|p| p == "Apple_Terminal")
        {
            return Self::Ansi256;
        }
        Self::Ansi16
    }

    /// True when ANSI styling is enabled.
    pub fn is_styled(self) -> bool {
        self != Self::Plain
    }
}

/// Semantic brand color roles (never raw white or black body ink).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Primary brand teal (`#2BB3A6` / 256:`37` / 16:`36`).
    Teal,
    /// Brand mint highlight (`#5FD0C4` / 256:`79` / 16:`36`).
    Mint,
    /// Brand warm amber (`#F0A35A` / 256:`215` / 16:`33`).
    Amber,
    /// Error / blocked crimson (`#E5534B` / 256:`167` / 16:`31`).
    Crimson,
    /// Secondary muted text (`\x1b[2m`).
    Dim,
    /// Emphasized default terminal foreground (`\x1b[1m`).
    Bold,
}

impl Tone {
    fn sgr(self, tier: ColorTier) -> Option<&'static str> {
        match tier {
            ColorTier::Plain => None,
            ColorTier::TrueColor => Some(match self {
                Tone::Teal => "38;2;43;179;166",
                Tone::Mint => "38;2;95;208;196",
                Tone::Amber => "38;2;240;163;90",
                Tone::Crimson => "38;2;229;83;75",
                Tone::Dim => "2",
                Tone::Bold => "1",
            }),
            ColorTier::Ansi256 => Some(match self {
                Tone::Teal => "38;5;37",
                Tone::Mint => "38;5;79",
                Tone::Amber => "38;5;215",
                Tone::Crimson => "38;5;167",
                Tone::Dim => "2",
                Tone::Bold => "1",
            }),
            ColorTier::Ansi16 => Some(match self {
                Tone::Teal | Tone::Mint => "36",
                Tone::Amber => "33",
                Tone::Crimson => "31",
                Tone::Dim => "2",
                Tone::Bold => "1",
            }),
        }
    }
}

/// Unified status glyph vocabulary (always paired with plain English words).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    /// Active / working (`●` / `*`, brand teal).
    Active,
    /// Waiting / idle / offline (`○` / `o`, dim).
    Waiting,
    /// Attention / cooldown / paused / unread / warning (`◆` / `!`, brand amber).
    Attention,
    /// Complete / healthy (`✓` / `+`, brand teal).
    Ok,
    /// Error / blocked / failed / dead (`✗` / `x`, crimson).
    Error,
}

impl Glyph {
    fn ch(self, utf8: bool) -> &'static str {
        if utf8 {
            match self {
                Glyph::Active => "●",
                Glyph::Waiting => "○",
                Glyph::Attention => "◆",
                Glyph::Ok => "✓",
                Glyph::Error => "✗",
            }
        } else {
            match self {
                Glyph::Active => "*",
                Glyph::Waiting => "o",
                Glyph::Attention => "!",
                Glyph::Ok => "+",
                Glyph::Error => "x",
            }
        }
    }

    fn tone(self) -> Tone {
        match self {
            Glyph::Active | Glyph::Ok => Tone::Teal,
            Glyph::Waiting => Tone::Dim,
            Glyph::Attention => Tone::Amber,
            Glyph::Error => Tone::Crimson,
        }
    }
}

/// True when stdout is a real interactive terminal.
pub fn stdout_is_tty() -> bool {
    std::io::stdout().is_terminal()
}

/// True when `mnemo onboard` should draw its person-facing terminal view.
/// Under `dev-hooks`, `MNEMO_DEV_ONBOARD_TTY` enables TTY output for tests.
pub fn onboard_is_tty() -> bool {
    #[cfg(feature = "dev-hooks")]
    if std::env::var_os("MNEMO_DEV_ONBOARD_TTY").is_some() {
        return true;
    }
    stdout_is_tty()
}

/// True when `mnemo watch` should treat stdout as an interactive terminal.
/// Under `dev-hooks`, `MNEMO_DEV_TTY` enables TTY styling in integration tests.
pub fn watch_is_tty() -> bool {
    #[cfg(feature = "dev-hooks")]
    if std::env::var_os("MNEMO_DEV_TTY").is_some() {
        return true;
    }
    stdout_is_tty()
}

/// Detect whether the locale supports UTF-8 glyphs.
pub fn supports_utf8() -> bool {
    for key in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(val) = std::env::var(key) {
            if !val.is_empty() {
                let lower = val.to_ascii_lowercase();
                if lower == "c" || lower == "posix" {
                    return false;
                }
                return lower.contains("utf-8") || lower.contains("utf8");
            }
        }
    }
    true
}

/// Detect terminal width safely (preserving `#![forbid(unsafe_code)]`).
///
/// Precedence: explicit `--width` -> `COLUMNS` env -> Unix `tcgetwinsize` -> `80`.
pub fn detect_width(explicit: Option<usize>) -> usize {
    if let Some(w) = explicit.filter(|&w| w > 0) {
        return w;
    }
    if let Ok(cols) = std::env::var("COLUMNS") {
        if let Ok(w) = cols.trim().parse::<usize>() {
            if w > 0 {
                return w;
            }
        }
    }
    #[cfg(unix)]
    if stdout_is_tty() {
        if let Ok(ws) = rustix::termios::tcgetwinsize(std::io::stdout()) {
            if ws.ws_col > 0 {
                return ws.ws_col as usize;
            }
        }
    }
    80
}

/// Detect terminal height (rows) safely (preserving `#![forbid(unsafe_code)]`).
///
/// Precedence: explicit -> `LINES` env -> Unix `tcgetwinsize` -> `24`.
pub fn detect_height(explicit: Option<usize>) -> usize {
    if let Some(h) = explicit.filter(|&h| h > 0) {
        return h;
    }
    if let Ok(rows) = std::env::var("LINES") {
        if let Ok(h) = rows.trim().parse::<usize>() {
            if h > 0 {
                return h;
            }
        }
    }
    #[cfg(unix)]
    if stdout_is_tty() {
        if let Ok(ws) = rustix::termios::tcgetwinsize(std::io::stdout()) {
            if ws.ws_row > 0 {
                return ws.ws_row as usize;
            }
        }
    }
    24
}

/// Effective content width clamped to [`MAX_WIDTH`] (88 cols) when `raw >= 100`.
pub fn content_width(raw: usize) -> usize {
    if raw >= 100 {
        MAX_WIDTH
    } else {
        raw.max(20)
    }
}

/// Short display name for a `.mnemo` brain path (its filename).
pub fn brain_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// Truncate `s` to at most `max_cols` characters, appending an ellipsis when cut.
pub fn truncate_cols(s: &str, max_cols: usize, utf8: bool) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_cols {
        return s.to_string();
    }
    if max_cols == 1 {
        return if utf8 { "…" } else { "." }.to_string();
    }
    let take = max_cols - 1;
    let mut out: String = s.chars().take(take).collect();
    out.push(if utf8 { '…' } else { '.' });
    out
}

/// Shared terminal renderer holding detected tier, responsive width, and glyph mode.
#[derive(Clone, Debug)]
pub struct Pen {
    tier: ColorTier,
    raw_width: usize,
    width: usize,
    utf8: bool,
}

impl Pen {
    /// Construct a `Pen` with explicit settings.
    pub fn new(tier: ColorTier, raw_width: usize, utf8: bool) -> Self {
        Self {
            tier,
            raw_width,
            width: content_width(raw_width),
            utf8,
        }
    }

    /// Construct a `Pen` for stdout, only enabling ANSI styling when `is_tty` is true.
    pub fn for_stdout(is_tty: bool, explicit_width: Option<usize>) -> Self {
        let tier = ColorTier::detect(is_tty);
        let raw_width = detect_width(explicit_width);
        Self::new(tier, raw_width, supports_utf8())
    }

    /// Construct a `Pen` for `mnemo watch` text rendering: strictly plain when
    /// stdout is not a TTY (pipes/redirects), or when `NO_COLOR` / `TERM=dumb`.
    pub fn for_watch(explicit_width: Option<usize>) -> Self {
        Self::for_stdout(watch_is_tty(), explicit_width)
    }

    /// Active color tier.
    #[allow(dead_code)]
    pub fn tier(&self) -> ColorTier {
        self.tier
    }

    /// Painted status glyph alone (always pair with plain English words).
    pub fn glyph_str(&self, glyph: Glyph) -> String {
        self.paint(glyph.tone(), glyph.ch(self.utf8))
    }

    /// Effective content width (`<= 88` when terminal `>= 100`).
    pub fn width(&self) -> usize {
        self.width
    }

    /// True when the terminal is below the 52-column phone breakpoint.
    pub fn is_phone(&self) -> bool {
        self.raw_width < PHONE_BREAKPOINT
    }

    /// True when UTF-8 glyphs are enabled.
    pub fn utf8(&self) -> bool {
        self.utf8
    }

    /// Separator dot (`·` in UTF-8, `|` in ASCII).
    pub fn dot(&self) -> &'static str {
        if self.utf8 {
            "·"
        } else {
            "|"
        }
    }

    /// Paint `text` with a semantic [`Tone`].
    pub fn paint(&self, tone: Tone, text: &str) -> String {
        match tone.sgr(self.tier) {
            Some(code) => format!("\x1b[{code}m{text}\x1b[0m"),
            None => text.to_string(),
        }
    }

    /// The emnemo ANSI italic wordmark (`\x1b[1;3mem\x1b[23mnemo\x1b[0m`),
    /// degrading to plain `emnemo` under `Plain`.
    pub fn wordmark(&self) -> String {
        if self.tier.is_styled() {
            "\x1b[1;3mem\x1b[23mnemo\x1b[0m".to_string()
        } else {
            "emnemo".to_string()
        }
    }

    /// Borderless hairline rule clamped to `self.width` (max 88 columns).
    pub fn hairline(&self) -> String {
        let ch = if self.utf8 { '─' } else { '-' };
        let rule: String = std::iter::repeat_n(ch, self.width).collect();
        self.paint(Tone::Dim, &rule)
    }

    /// Section title (bold default foreground, borderless).
    pub fn section(&self, title: &str) -> String {
        self.paint(Tone::Bold, title)
    }

    /// Unified status glyph paired with a plain-English label.
    pub fn badge(&self, glyph: Glyph, label: &str) -> String {
        let sym = glyph.ch(self.utf8);
        let tone = glyph.tone();
        format!("{} {}", self.paint(tone, sym), self.paint(tone, label))
    }

    /// Bracketed 9-column tag (`[  OK   ]`, `[ ADDED ]`, ...), coloring only
    /// the inner word with `tone`.
    pub fn bracket_tag(&self, padded_word: &str, tone: Tone) -> String {
        let lead = padded_word.len() - padded_word.trim_start().len();
        let tail = padded_word.len() - padded_word.trim_end().len();
        format!(
            "[{}{}{}]",
            &padded_word[..lead],
            self.paint(tone, padded_word.trim()),
            &padded_word[padded_word.len() - tail..]
        )
    }

    /// ASCII `###` percentage progress bar: `[########--------] 50%`.
    /// Uses 10 cells on phone widths (`< 52` cols) and 16 cells otherwise.
    pub fn progress_bar(&self, done: usize, total: usize) -> String {
        let cells = if self.is_phone() { 10 } else { 16 };
        let pct = done
            .saturating_mul(100)
            .checked_div(total)
            .unwrap_or(0)
            .min(100);
        let filled = if total == 0 {
            0
        } else if done >= total {
            cells
        } else {
            done.saturating_mul(cells)
                .checked_div(total)
                .unwrap_or(0)
                .min(cells)
        };
        let empty = cells.saturating_sub(filled);
        let fill_str = "#".repeat(filled);
        let empty_str = "-".repeat(empty);
        format!(
            "{}{}{}{} {}%",
            self.paint(Tone::Dim, "["),
            if fill_str.is_empty() {
                String::new()
            } else {
                self.paint(Tone::Teal, &fill_str)
            },
            if empty_str.is_empty() {
                String::new()
            } else {
                self.paint(Tone::Dim, &empty_str)
            },
            self.paint(Tone::Dim, "]"),
            pct
        )
    }

    /// Symmetric 4-row, 7-column sealed-file padlock `M` mark beside stacked
    /// right-hand lines (`emnemo [subtitle]`, `line2`, `line3`, optional
    /// `line4`).
    ///
    /// Every mark row is strictly 7 display columns wide, followed by 2 spaces
    /// whenever right-hand text is present (so all right-hand lines start at
    /// exact column 9). When `line4` is `None` or empty, row 4 emits only the
    /// 7-column mark with zero trailing whitespace. Each right-hand line is
    /// capped to `self.width.saturating_sub(9)` so wide terminals show full
    /// plain English while narrow phone screens stay strictly within width.
    pub fn compact_header(
        &self,
        subtitle: Option<&str>,
        line2: &str,
        line3: &str,
        line4: Option<&str>,
    ) -> Vec<String> {
        let text_budget = self.width.saturating_sub(MARK_COL_WIDTH);

        let (m1, m2, m3, m4) = if self.utf8 {
            (
                format!("  {}  ", self.paint(Tone::Amber, "╭─╮")),
                format!(
                    "{}{}",
                    self.paint(Tone::Teal, "╭─┴─┴─"),
                    self.paint(Tone::Mint, "╮")
                ),
                format!(
                    "{}{}{}",
                    self.paint(Tone::Teal, "│  "),
                    self.paint(Tone::Bold, "M"),
                    self.paint(Tone::Teal, "  │")
                ),
                self.paint(Tone::Teal, "╰─────╯"),
            )
        } else {
            (
                format!("  {}  ", self.paint(Tone::Amber, ".-.")),
                format!(
                    "{}{}",
                    self.paint(Tone::Teal, "+-----"),
                    self.paint(Tone::Mint, "+")
                ),
                format!(
                    "{}{}{}",
                    self.paint(Tone::Teal, "|  "),
                    self.paint(Tone::Bold, "M"),
                    self.paint(Tone::Teal, "  |")
                ),
                self.paint(Tone::Teal, "+-----+"),
            )
        };

        let right1 = match subtitle {
            Some(sub) if !sub.is_empty() => {
                let prefix_len = "emnemo ".chars().count();
                if text_budget > prefix_len {
                    let sub_clean = truncate_cols(sub, text_budget - prefix_len, self.utf8);
                    format!("{} {}", self.wordmark(), self.paint(Tone::Dim, &sub_clean))
                } else {
                    self.wordmark()
                }
            }
            _ => self.wordmark(),
        };
        let right2 = truncate_cols(line2, text_budget, self.utf8);
        let right3 = self.paint(Tone::Dim, &truncate_cols(line3, text_budget, self.utf8));
        let row4 = match line4.map(str::trim).filter(|s| !s.is_empty()) {
            Some(l4) if text_budget > 0 => {
                let right4 = self.paint(Tone::Dim, &truncate_cols(l4, text_budget, self.utf8));
                format!("{m4}  {right4}")
            }
            _ => m4,
        };

        vec![
            format!("{m1}  {right1}"),
            format!("{m2}  {right2}"),
            format!("{m3}  {right3}"),
            row4,
        ]
    }

    /// Wrap `text` after `lead` (whose visible column width is `lead_width`),
    /// using a hanging indent of `hang_indent` (at least 2 columns) so wrapped
    /// continuation lines never bleed back to column 0.
    ///
    /// Keeps backtick-delimited commands together when they fit on a line, and
    /// splits overlong tokens when needed so no line exceeds `self.width`.
    pub fn wrap_indented(
        &self,
        lead: &str,
        lead_width: usize,
        hang_indent: usize,
        text: &str,
    ) -> String {
        let hang = hang_indent.max(2).min(self.width.saturating_sub(8).max(2));
        let first_room = self.width.saturating_sub(lead_width).max(1);
        let cont_room = self.width.saturating_sub(hang).max(1);

        // Tokenize while keeping backtick spans intact when they fit.
        let mut raw_tokens: Vec<String> = Vec::new();
        let mut in_ticks = false;
        for w in text.split_whitespace() {
            match raw_tokens.last_mut() {
                Some(last) if in_ticks => {
                    last.push(' ');
                    last.push_str(w);
                }
                _ => raw_tokens.push(w.to_string()),
            }
            if w.matches('`').count() % 2 == 1 {
                in_ticks = !in_ticks;
            }
        }

        // If a backtick span is wider than cont_room, break it back into words
        // so narrow phone widths never overflow.
        let mut words: Vec<String> = Vec::new();
        for tok in raw_tokens {
            if tok.chars().count() > cont_room && tok.contains(' ') {
                for sub in tok.split_whitespace() {
                    words.push(sub.to_string());
                }
            } else {
                words.push(tok);
            }
        }

        let mut out = String::from(lead);
        let mut cur_len = 0usize;
        let mut is_first = true;
        let indent_str = " ".repeat(hang);

        for w in words {
            let room = if is_first { first_room } else { cont_room };
            let w_len = w.chars().count();

            if cur_len > 0 && cur_len + 1 + w_len > room {
                out.push('\n');
                out.push_str(&indent_str);
                cur_len = 0;
                is_first = false;
            }

            let room = if is_first { first_room } else { cont_room };
            if w_len <= room {
                if cur_len > 0 {
                    out.push(' ');
                    cur_len += 1;
                }
                out.push_str(&w);
                cur_len += w_len;
            } else {
                // Hard-split a single unspaced token wider than `room`.
                if cur_len > 0 {
                    out.push('\n');
                    out.push_str(&indent_str);
                    cur_len = 0;
                    is_first = false;
                }
                let chars: Vec<char> = w.chars().collect();
                let mut pos = 0;
                while pos < chars.len() {
                    let chunk_room = if is_first { first_room } else { cont_room };
                    let take = chunk_room.min(chars.len() - pos);
                    for &c in &chars[pos..pos + take] {
                        out.push(c);
                    }
                    pos += take;
                    cur_len = take;
                    if pos < chars.len() {
                        out.push('\n');
                        out.push_str(&indent_str);
                        cur_len = 0;
                        is_first = false;
                    }
                }
            }
        }
        out
    }

    /// Convenience wrapper for `onboard.rs` lines (hanging indent matches
    /// `lead_width` on standard terminals, clamped safely on narrow screens).
    pub fn line(&self, lead: &str, lead_width: usize, text: &str) -> String {
        self.wrap_indented(lead, lead_width, lead_width, text)
    }
}

/// Strip ANSI CSI sequences (`\x1b[...m` etc.) for display-width measurement.
#[cfg(test)]
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if ('@'..='~').contains(&nc) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_header_4_row_padlock_mark_exact_7_cols_and_col_9_alignment() {
        let utf8_marks = ["  ╭─╮  ", "╭─┴─┴─╮", "│  M  │", "╰─────╯"];
        let ascii_marks = ["  .-.  ", "+-----+", "|  M  |", "+-----+"];

        for (utf8, expected_marks) in [(true, utf8_marks), (false, ascii_marks)] {
            for tier in [
                ColorTier::Plain,
                ColorTier::Ansi16,
                ColorTier::Ansi256,
                ColorTier::TrueColor,
            ] {
                for width in [36usize, 80, 120] {
                    let pen = Pen::new(tier, width, utf8);
                    let max_cols = pen.width();

                    // With 4th line present: all 4 rows align right-hand text at exact col 9.
                    let lines4 = pen.compact_header(
                        Some("watch"),
                        "project.mnemo",
                        "43,048 memories · 0 conflicts",
                        Some("sync off"),
                    );
                    assert_eq!(lines4.len(), 4);
                    for (i, line) in lines4.iter().enumerate() {
                        let vis = strip_ansi(line);
                        assert!(
                            vis.chars().count() <= max_cols,
                            "row {i} exceeded {max_cols} cols: {vis:?}"
                        );
                        let mark: String = vis.chars().take(7).collect();
                        assert_eq!(mark, expected_marks[i], "utf8={utf8} tier={tier:?} row {i}");
                        let gap: String = vis.chars().skip(7).take(2).collect();
                        assert_eq!(
                            gap, "  ",
                            "row {i} must have 2-space gap before col 9: {vis:?}"
                        );
                        let col9 = vis.chars().nth(9);
                        assert!(
                            col9.is_some_and(|c| !c.is_whitespace()),
                            "row {i} right-hand text must start at col 9: {vis:?}"
                        );
                    }

                    // With 4th line None/empty: row 4 is exact 7-col mark with zero trailing spaces.
                    for empty in [None, Some(""), Some("   ")] {
                        let lines3 = pen.compact_header(
                            Some("onboard"),
                            "project.mnemo",
                            "local scope",
                            empty,
                        );
                        assert_eq!(lines3.len(), 4);
                        let row4_vis = strip_ansi(&lines3[3]);
                        assert_eq!(row4_vis, expected_marks[3]);
                        assert_eq!(row4_vis.chars().count(), 7);
                        assert!(!row4_vis.ends_with(' '));
                    }
                }
            }
        }
    }

    #[test]
    fn fmt_commas_formats_thousands_cleanly() {
        assert_eq!(fmt_commas(0), "0");
        assert_eq!(fmt_commas(7), "7");
        assert_eq!(fmt_commas(999), "999");
        assert_eq!(fmt_commas(1000), "1,000");
        assert_eq!(fmt_commas(43048), "43,048");
        assert_eq!(fmt_commas(1234567), "1,234,567");
    }

    #[test]
    fn progress_bar_uses_10_cells_on_phone_and_16_on_standard() {
        let phone = Pen::new(ColorTier::Plain, 36, true);
        assert_eq!(phone.progress_bar(1, 2), "[#####-----] 50%");
        let std = Pen::new(ColorTier::Plain, 80, true);
        assert_eq!(std.progress_bar(1, 2), "[########--------] 50%");
        assert_eq!(std.progress_bar(0, 0), "[----------------] 0%");
        assert_eq!(std.progress_bar(6, 6), "[################] 100%");
    }

    #[test]
    fn wrap_indented_never_bleeds_to_col_0_or_overflows_phone_width() {
        let pen = Pen::new(ColorTier::Plain, 36, true);
        let wrapped = pen.wrap_indented(
            "  worker-a ",
            11,
            4,
            "working on v0221-2-very-long-task-slug-identifier with extra plain text",
        );
        for (i, line) in wrapped.lines().enumerate() {
            assert!(
                line.chars().count() <= 36,
                "line {i} overflowed 36 cols: {line:?}"
            );
            if i > 0 {
                assert!(
                    line.starts_with("  "),
                    "continuation line {i} bled to col 0: {line:?}"
                );
            }
        }
    }

    #[test]
    fn wide_terminal_clamps_to_88_cols() {
        let pen = Pen::new(ColorTier::Plain, 140, true);
        assert_eq!(pen.width(), 88);
        assert_eq!(pen.hairline().chars().count(), 88);
    }

    #[test]
    fn color_tiers_emit_expected_brand_codes() {
        let tc = Pen::new(ColorTier::TrueColor, 80, true);
        assert_eq!(tc.paint(Tone::Teal, "OK"), "\x1b[38;2;43;179;166mOK\x1b[0m");
        assert_eq!(
            tc.paint(Tone::Amber, "WARN"),
            "\x1b[38;2;240;163;90mWARN\x1b[0m"
        );
        assert_eq!(tc.wordmark(), "\x1b[1;3mem\x1b[23mnemo\x1b[0m");

        let c256 = Pen::new(ColorTier::Ansi256, 80, true);
        assert_eq!(c256.paint(Tone::Teal, "OK"), "\x1b[38;5;37mOK\x1b[0m");
        assert_eq!(c256.paint(Tone::Amber, "WARN"), "\x1b[38;5;215mWARN\x1b[0m");

        let c16 = Pen::new(ColorTier::Ansi16, 80, true);
        assert_eq!(c16.paint(Tone::Teal, "OK"), "\x1b[36mOK\x1b[0m");
        assert_eq!(c16.paint(Tone::Crimson, "FAILED"), "\x1b[31mFAILED\x1b[0m");

        let plain = Pen::new(ColorTier::Plain, 80, true);
        assert_eq!(plain.paint(Tone::Teal, "OK"), "OK");
        assert_eq!(plain.wordmark(), "emnemo");
    }
}

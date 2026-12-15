# The emnemo brand

**The user locked this on 2026-11-19 (REV-013.1, `decision.brand`).** The
site, `mnemo inspect`, the social preview, the docs and any app screens
use this mark and these colors. Changing either is a brand rethink, and
only the user starts one.

## The mark

A sealed file with an `M` on it: an amber shackle (encrypted), a teal
file with a mint folded corner (one file), and the site's 45° `M`.

| File | Use |
|---|---|
| [`img/logo.svg`](img/logo.svg) | the mark, in color, on light or dark |
| [`img/logo-mono-dark.svg`](img/logo-mono-dark.svg) | one color, on a dark surface |
| [`img/logo-mono-light.svg`](img/logo-mono-light.svg) | one color, on a light surface |

Its four colors are fixed in both themes: shackle `#F0A35A`, file
`#0E7C74`, fold `#5FD0C4`, `M` `#FFFFFF`.

**Rules:**
- Put the mark straight on the background or a surface, never inside a
  teal box: it's already a teal file.
- Never recolor it for a theme, stretch it, change the `M`'s angle, or
  add a shadow, glow or gradient. No brain, neural-net or fish pictures
  beside it.
- It stays sharp down to 16 px (the favicon). Leave an eighth of its
  width clear around it next to the wordmark.
- **The wordmark** is *em*nemo (user decision 2026-12-14,
  `decision.brand-emnemo`, superseding the 2026-12-02 partial split): all
  lowercase, `em` in italics and `nemo` upright (`<em>em</em>nemo` in HTML),
  in the system sans at weight 700, letter spacing -0.01em to -0.025em, in
  `--ink`. **emnemo** is the overall product name across all user-facing copy
  (site, READMEs, guides, docs, plugin metadata, and CLI banners) — never draw
  a brand split between open-source and commercial/site naming. In running text
  write it plain, as `emnemo`. Technical identifiers stay unchanged:
  `mnemo-engine` is the package name (crates.io, PyPI, npm; `mnemo_engine`
  Rust/Python imports; `@emnemo/mnemo-engine-*` native subpackages), `mnemo`
  is the CLI executable, and `.mnemo` is the file extension.

## The colors

`index.html` is the source; these tables copy its tokens. A new surface
takes its colors from them.

### Light Theme (`:root`, default)

| Token | Value | Role |
|---|---|---|
| `--bg` | `#FBFAF7` | Warm paper primary canvas (`theme-color` light) |
| `--bg-2` | `#F5F3EE` | Secondary warm band / alternating section background |
| `--surface` | `#FFFFFF` | Elevated cards, panels, dialogs |
| `--surface-2` | `#F4F2EC` | Subtle inset panels, inline `<code>` fill |
| `--ink` | `#15181E` | Primary headings & body text |
| `--ink-2` | `#4A5160` | Secondary body copy, nav links |
| `--ink-3` | `#6E7583` | Muted labels, metadata, captions |
| `--line` | `#E7E3DA` | Hairline borders & dividers |
| `--line-2` | `#D9D4C8` | Emphasized borders & control outlines |
| `--accent` | `#0E7C74` | Primary brand teal (buttons, focus rings, logo body) |
| `--accent-ink` | `#0A5E58` | High-contrast teal for links & text on light surfaces |
| `--accent-tint` | `#E3F2EF` | Soft teal tint for announcement bars, badges, callouts |
| `--on-accent` | `#FFFFFF` | Text/icons placed on `--accent` |
| `--amber` | `#A34B07` | High-contrast amber for text/warnings on light surfaces |
| `--amber-tint` | `#FDF1E3` | Soft amber callout tint |
| `--nav-bg` | `rgba(251,250,247,.85)` | Sticky frosted navbar background |

### Dark Theme (`prefers-color-scheme: dark` / `:root[data-theme="dark"]`)

| Token | Value | Role |
|---|---|---|
| `--bg` | `#0E1113` | Deep obsidian slate primary canvas (`theme-color` dark, `social-preview.png` BG) |
| `--bg-2` | `#12161A` | Secondary band / alternating section background |
| `--surface` | `#151A1D` | Elevated cards & panels (`social-preview.png` card) |
| `--surface-2` | `#1B2125` | Inset panels, code pills (`social-preview.png` layer rows) |
| `--ink` | `#E8EAED` | Primary headings & body text |
| `--ink-2` | `#AEB5BD` | Secondary body copy, nav links |
| `--ink-3` | `#848C96` | Muted labels, metadata, layer-3 bar |
| `--line` | `#252C31` | Hairline borders & dividers |
| `--line-2` | `#333C42` | Emphasized borders & control outlines |
| `--accent` | `#2BB3A6` | Luminous brand teal for dark surfaces |
| `--accent-ink` | `#6FD6CB` | High-contrast mint-teal for links & dark-surface highlights |
| `--accent-tint` | `rgba(43,179,166,.13)` | Soft teal tint on dark surfaces |
| `--on-accent` | `#06201D` | Dark ink placed on `--accent` buttons |
| `--amber` | `#F0A35A` | Signature warm amber (logo lock shackle, dark warnings/accents) |
| `--amber-tint` | `rgba(240,163,90,.12)` | Soft amber callout tint on dark surfaces |
| `--nav-bg` | `rgba(14,17,19,.82)` | Sticky frosted navbar background |

### Terminal Surface (Always Dark in Both Themes)

| Token | Light Mode Value | Dark Mode Value | Role |
|---|---|---|---|
| `--term-bg` | `#101518` | `#0B0F11` | Terminal body |
| `--term-bar` | `#161D21` | `#12181B` | Terminal chrome header |
| `--term-line` | `#232C31` | `#1F272B` | Terminal divider |
| `--term-ink` | `#D7DCE0` | `#D7DCE0` | Terminal output text |
| `--term-dim` | `#7F8A93` | `#7F8A93` | Terminal comments / dim output |
| `--term-accent` | `#5FD0C4` | `#5FD0C4` | Prompt `$`, success tags, logo fold highlight |
| `--term-amber` | `#F0A35A` | `#F0A35A` | Warnings, lock accent |
| `--term-user` | `#E8EAED` | `#E8EAED` | User-typed commands |

### Syntax Highlighting Tokens

| Token | Light Mode | Dark Mode | Role |
|---|---|---|---|
| `--code-ink` | `#2B303B` | `#D7DCE0` | Default code ink |
| `--code-k` | `#7C3AED` | `#C4A7FF` | Keywords |
| `--code-s` | `#0F766E` | `#6FD6CB` | Strings |
| `--code-n` | `#B45309` | `#F0A35A` | Numbers / constants |
| `--code-c` | `#7E8590` | `#7F8A93` | Comments |
| `--code-f` | `#1D4ED8` | `#8AB4FF` | Functions |
| `--code-t` | `#A16207` | `#E8C37A` | Types |

### Type and radii
- **Sans stack (`--sans`):** `ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif` (zero webfont download overhead).
- **Mono stack (`--mono`):** `ui-monospace, "SF Mono", SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace`.
- **Radii:** `--radius: 12px` (cards/panels), `--radius-sm: 8px` (buttons/inputs), `5px` (inline `<code>`).

## Terminal CLI

Interactive terminal surfaces (`mnemo watch`, `mnemo onboard`, and interactive TTY runs of `mnemo about` and `mnemo sync status`) share one styling module (`mnemo/src/bin/mnemo/term.rs`) so the CLI matches `emnemo.com` and `mnemo inspect` without visual drift or TUI crate bloat.

### Strict omission rules

Decorative styling, ANSI escape sequences, and the ASCII header are **strictly omitted** on:
- `--format json` and `--format jsonl`
- non-TTY pipes and redirected stdout (`!stdout.is_terminal()`)
- `mnemo hook ...` (all editor hooks)
- `mnemo boot` (session-start briefing)
- `NO_COLOR` (set and non-empty) or `TERM=dumb` (plain text only, zero `\x1b` bytes)

### 3-tier color downgrade

Color capability degrades cleanly in three tiers (plus plain) so modern terminals, macOS `Terminal.app`, tmux, and monochrome pipes all stay crisp:

| Tier | Detection | Escape format |
|---|---|---|
| **TrueColor (24-bit)** | TTY, no `NO_COLOR`, `TERM != dumb`, and `COLORTERM` is `truecolor` or `24bit` | `\x1b[38;2;R;G;Bm` |
| **256-color** | TTY, no `NO_COLOR`, `TERM != dumb`, and `TERM` contains `256color` or `TERM_PROGRAM=Apple_Terminal` | `\x1b[38;5;Nm` |
| **16-color** | TTY, no `NO_COLOR`, `TERM != dumb` (fallback) | `\x1b[Nm` |
| **Plain** | `NO_COLOR` non-empty, `TERM=dumb`, non-TTY, or `--format json` | none |

**Light and dark terminal rule:** never hardcode white (`#FFFFFF` / `97`) or black (`#000000` / `30`) for body ink. Primary text always uses the terminal's default foreground, and secondary labels/metadata use ANSI dim (`\x1b[2m`), so both light and dark terminal profiles stay readable.

### Semantic CLI palette

| Role | Hex (TrueColor) | 256-color | 16-color | Usage |
|---|---|---|---|---|
| **Brand teal** | `#2BB3A6` (`43,179,166`) | `37` | `36` (cyan) | Mark file body, progress fill `#`, active/working, `OK`, `ADDED`, next commands |
| **Brand mint** | `#5FD0C4` (`95,208,196`) | `79` | `36` (cyan) | Mark folded corner, subtle secondary accents |
| **Brand amber** | `#F0A35A` (`240,163,90`) | `215` | `33` (yellow) | Mark lock shackle, cooldowns/paused, unread counts, `UPDATED`, `REMOVED`, `WARN`, conflicts |
| **Crimson** | `#E5534B` (`229,83,75`) | `167` | `31` (red) | Strictly `FAILED`, `DEAD`, `blocked`, and errors |
| **Dim** | default + `\x1b[2m` | `2` | `2` | Waiting/idle/offline, `SKIPPED`, hairline rules, unfilled progress `-`, secondary metadata |

### ANSI wordmark and status glyphs

- **Wordmark:** `\x1b[1;3mem\x1b[23mnemo\x1b[0m` when styling is enabled (`emnemo` in plain/`NO_COLOR` mode).
- **Status glyphs** are always paired with plain English words (never bare symbols and never cryptic abbreviations like `cd`, `pid`, or `ok`):

| State | UTF-8 | ASCII fallback | Color | Example label |
|---|---|---|---|---|
| Active / working | `●` | `*` | Brand teal | `● working` |
| Waiting / idle / offline | `○` | `o` | Dim | `○ waiting`, `○ offline` |
| Attention / cooldown / unread / warn | `◆` | `!` | Brand amber | `◆ paused cooldown 12s` |
| Complete / healthy | `✓` | `+` | Brand teal | `✓ done` |
| Error / blocked / failed / dead | `✗` | `x` | Crimson | `✗ blocked` |

### Borderless, mobile-safe layout

- **Zero outer boxes:** never draw `┌─┐│└─┘` or `+---+` outer frames around content. Separate sections with a hairline rule (`─` in UTF-8, `-` in ASCII) clamped to `min(width, 88)` columns.
- **Responsive breakpoints:**
  - `< 52` columns (phone / narrow pane): compact stacked rows, 10-column progress bar `[#####-----] 50%`.
  - `52–99` columns (standard terminal): full width, 16-column progress bar `[########--------] 50%`.
  - `>= 100` columns (wide desktop): content width capped at `88` columns.
- **Hanging indentation:** wrapped body and detail lines preserve a minimum 2-space hanging indent (or align under their lead/tag column) and **never bleed back to column 0**.
- **ASCII `###` percentage progress bars:** `[########--------] 50%` (16 columns standard, 10 columns on `< 52` phone width), with `#` in brand teal and `-` / brackets in dim.

### Compact 4-row padlock mark header

On interactive TTY surfaces, the sealed-file `M` padlock mark renders in a symmetric **4-row, 7-column** block followed by a 2-space gap so every stacked right-hand line (`emnemo [subtitle]`, brain name, comma-formatted counts, and optional 4th status line such as `sync off`) aligns strictly at **column 9**. Right-hand lines cap to `width - 9` so wide terminals show full plain English (`43,048 memories · 0 conflicts`) while narrow 36-column phone panes show compact counts (`43,048 mem · 0 conf`) without wrapping. When the 4th line is omitted, row 4 renders only the 7-column mark with zero trailing spaces.

UTF-8 (default):

```text
  ╭─╮    emnemo watch
╭─┴─┴─╮  project.mnemo
│  M  │  43,048 memories · 0 conflicts
╰─────╯  sync off
```

Plain ASCII fallback (`LC_ALL=C` / `LANG=C`):

```text
  .-.    emnemo watch
+-----+  project.mnemo
|  M  |  43,048 memories | 0 conflicts
+-----+  sync off
```

Color mapping on the mark: lock shackle (`╭─╮` / `.-.`) in brand amber, file body (`╭─┴─┴─`, `│  `, `  │`, `╰─────╯`) in brand teal, top-right corner (`╮` / `+`) in brand mint, and `M` in bold default terminal foreground.

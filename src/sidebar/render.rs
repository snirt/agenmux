use crate::app_config::{Action, Color, Ink, Keymap, Palette};
use crate::input::term_size;
use std::io::Write;
use unicode_width::UnicodeWidthStr;

use super::overlay::{current_tag, Overlay};
use super::ui::{bar, TopBar};
use super::{Sidebar, VisiblePane, E};

#[cfg(test)]
const SPIN: [char; 8] = crate::app_config::Glyphs::Rich.set().spinner;

/// " · "-separated hint segments, skipping unbound (empty) ones.
pub(super) fn join(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Label the first active binding, omitting unbound actions.
pub(super) fn key_hint(keys: &Keymap, action: Action, what: &str) -> String {
    keys[&action]
        .first()
        .map_or(String::new(), |c| format!("{} {what}", c.label(true)))
}

pub(super) fn back_hint(keys: &Keymap, what: &str) -> String {
    let labels = [Action::Close, Action::Reset]
        .iter()
        .filter_map(|action| keys[action].first())
        .map(|c| c.label(true))
        .collect::<Vec<_>>();
    if labels.is_empty() {
        String::new()
    } else {
        format!("{} {what}", labels.join("/"))
    }
}

pub(super) fn nav_label(keys: &Keymap, short: bool, all: bool) -> String {
    let (down, up) = (&keys[&Action::Down], &keys[&Action::Up]);
    let pairs = if all { down.len().max(up.len()) } else { 1 };
    (0..pairs)
        .filter_map(|i| match (down.get(i), up.get(i)) {
            (Some(d), Some(u)) => Some(format!("{}/{}", d.label(short), u.label(short))),
            (Some(c), None) | (None, Some(c)) => Some(c.label(short)),
            (None, None) => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn fit_hint(hint: &str, width: usize) -> String {
    if hint.chars().count() <= width {
        return hint.into();
    }
    let mut segments: Vec<_> = hint.split(" · ").collect();
    let pinned = match segments.as_slice() {
        [help, settings, ..] if help.ends_with(" help") && settings.ends_with(" settings") => 2,
        [settings, ..] if settings.ends_with(" settings") => 1,
        _ => 0,
    };
    if pinned > 0 {
        let mut included = segments[..pinned].to_vec();
        let required = included.join(" · ");
        if required.chars().count() > width {
            return required.chars().take(width).collect();
        }
        for segment in segments.drain(pinned..) {
            let candidate = format!("{} · {segment}", included.join(" · "));
            if candidate.chars().count() > width {
                let result = included.join(" · ");
                return if result.chars().count() + 4 <= width {
                    format!("{result} · …")
                } else {
                    result
                };
            }
            included.push(segment);
        }
        return included.join(" · ");
    }
    let last = segments.last().copied().unwrap_or_default();
    let keep_suffix =
        last.ends_with(" settings") || (hint.starts_with("↵ nav ·") && last == "esc clear");
    if !keep_suffix {
        return hint.chars().take(width).collect();
    }

    let mut suffix = String::new();
    let mut omitted = false;
    while let Some(segment) = segments.pop() {
        let candidate = if suffix.is_empty() {
            segment.to_string()
        } else {
            format!("{segment} · {suffix}")
        };
        if candidate.chars().count() <= width {
            suffix = candidate;
        } else {
            omitted = true;
            break;
        }
    }
    if suffix.is_empty() {
        return hint.chars().take(width).collect();
    }
    if omitted {
        let with_ellipsis = format!("… · {suffix}");
        if with_ellipsis.chars().count() <= width {
            return with_ellipsis;
        }
    }
    suffix
}

pub(super) fn cursor_mark(
    palette: &Palette,
    selected: bool,
    plugin_selected: bool,
    state: &str,
) -> String {
    if !selected {
        return "  ".into();
    }
    let fg = palette
        .state_fg(state)
        .fg(if plugin_selected { "1" } else { "" });
    format!("{fg}❯{E}[0m ")
}

/// Terminal cells one text unit occupies: 0 for combining marks and other
/// zero-width code points, 2 for East Asian wide characters and emoji, 1
/// otherwise. A unit is one character, or a character followed by U+FE0F:
/// tmux draws such an emoji presentation sequence in two cells even when the
/// base character is narrow on its own.
pub(super) fn cell_width(unit: &str) -> usize {
    if unit.ends_with('\u{FE0F}') && unit.chars().count() == 2 {
        return 2;
    }
    unit.width()
}

/// Take the next text unit: the character plus a directly following U+FE0F.
fn next_unit(c: char, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut unit = String::from(c);
    if let Some(selector) = chars.next_if_eq(&'\u{FE0F}') {
        unit.push(selector);
    }
    unit
}

/// Visible-width clip of one styled line, padded to exactly `width` cells.
/// Escape sequences pass through; a truncated line ends in `…`.
pub(super) fn clip_width(line: &str, width: usize) -> String {
    let mut out = String::new();
    let mut shown = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            if chars.peek() == Some(&'[') {
                out.push(chars.next().unwrap());
                for parameter in chars.by_ref() {
                    out.push(parameter);
                    if ('@'..='~').contains(&parameter) {
                        break;
                    }
                }
            }
            continue;
        }
        let unit = next_unit(c, &mut chars);
        let cells = cell_width(&unit);
        let more = chars.peek().is_some_and(|next| *next != '\x1b');
        if shown + cells > width || (shown + cells == width && more) {
            if shown < width {
                out.push('…');
                shown += 1;
            }
            break;
        }
        out.push_str(&unit);
        shown += cells;
    }
    out.push_str(&" ".repeat(width.saturating_sub(shown)));
    out
}

/// Clip generated SGR/CSI frames without splitting an escape or wrapping a
/// logical click row. Widths are terminal cells (see `cell_width`).
pub(super) fn clip_frame(frame: &str, cols: usize, cap: usize) -> String {
    if cols == 0 || cap == 0 {
        return format!("{E}[H{E}[0m{E}[J");
    }
    let mut out = String::new();
    let mut row = 0;
    let mut col = 0;
    let mut chars = frame.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            if let Some(next) = chars.next() {
                out.push(next);
                if next == '[' {
                    let mut csi_column = 0usize;
                    let mut column_only = true;
                    let mut saw_digit = false;
                    for parameter in chars.by_ref() {
                        out.push(parameter);
                        if parameter.is_ascii_digit() && column_only {
                            saw_digit = true;
                            csi_column = csi_column
                                .saturating_mul(10)
                                .saturating_add(parameter as usize - '0' as usize);
                        } else if ('@'..='~').contains(&parameter) {
                            if parameter == 'G' && column_only {
                                col = if saw_digit { csi_column } else { 1 }.saturating_sub(1);
                            }
                            break;
                        } else {
                            column_only = false;
                        }
                    }
                }
            }
        } else if c == '\n' {
            out.push(c);
            col = 0;
            row += 1;
            if row >= cap {
                let tail: String = chars.collect();
                // Keep the historical clear-to-end suffix when already fitted.
                if tail == format!("{E}[J") {
                    out.push_str(&tail);
                } else {
                    out.push_str(&format!("{E}[0m{E}[J"));
                }
                break;
            }
        } else {
            let unit = next_unit(c, &mut chars);
            let cells = cell_width(&unit);
            if col + cells <= cols {
                out.push_str(&unit);
                col += cells;
            } else {
                // A wide character that no longer fits is dropped whole; pad
                // the last free cell so a row background still reaches the edge.
                if col < cols {
                    out.push(' ');
                }
                col = cols.max(col) + 1;
            }
        }
    }
    out
}

const SHINE_RADIUS: f32 = 6.0;

pub(super) struct AnimationFrame {
    size: (usize, usize),
    chrome: String,
    rows: Vec<PaintedRow>,
}

struct PaintedRow {
    screen_row: usize,
    animation: Option<RowAnimation>,
    text: String,
    last: String,
    scrollbar: Option<char>,
}

impl PaintedRow {
    fn append_patch(&self, frame: &mut String, cols: usize, left: usize) {
        use std::fmt::Write as _;
        let clipped = clip_frame(&self.last, cols, 1);
        let _ = write!(frame, "{E}[{};{left}H{E}[0m{clipped}", self.screen_row);
        if let Some(thumb) = self.scrollbar {
            let _ = write!(frame, "{E}[{}G{E}[2m{thumb}{E}[0m", left + cols - 1);
        }
    }
}

#[derive(Clone, Copy)]
enum RowAnimation {
    Shine(usize),
    FinishedPulse(usize),
}

impl RowAnimation {
    fn for_state(state: &str, from: usize) -> Option<Self> {
        match state {
            "working" => Some(Self::Shine(from)),
            "done" => Some(Self::FinishedPulse(from)),
            _ => None,
        }
    }

    fn apply(self, line: &str, effects: &TextEffects) -> Option<String> {
        let colors = effects.colors.as_ref()?;
        match self {
            Self::Shine(from) => effects
                .center
                .map(|center| shine_text(line, center, from, colors)),
            Self::FinishedPulse(from) => (effects.finished_strength > 0.0).then(|| {
                tint_text(line, from, |_, style| {
                    colors.blend(style, effects.finished_strength)
                })
            }),
        }
    }
}

struct TextEffects {
    center: Option<f32>,
    finished_strength: f32,
    colors: Option<AnimationColors>,
}

struct AnimationColors {
    text: [u8; 3],
    muted: [u8; 3],
    muted_style: String,
    contrast: u8,
}

const SHINE_STRENGTH: f32 = 0.68;
const FINISHED_STRENGTH: f32 = 0.55;

impl TextEffects {
    fn new(sb: &Sidebar, cols: usize) -> Self {
        let animate = sb.settings.settings.text_animations();
        let center = animate
            .then(|| shine_center(sb.text_animation_step, cols))
            .flatten();
        let finished_strength = if animate {
            f32::from(sb.finished_fade) / f32::from(u8::MAX) * FINISHED_STRENGTH
        } else {
            0.0
        };
        let colors = (center.is_some() || finished_strength > 0.0).then(|| {
            let light =
                sb.settings.settings.theme.base == Some(crate::app_config::ThemeBase::Light);
            AnimationColors::new(&sb.palette, light)
        });
        Self {
            center,
            finished_strength,
            colors,
        }
    }
}

impl AnimationColors {
    fn new(palette: &Palette, light: bool) -> Self {
        let light = palette.pane_bg.rgb().map_or(light, |[r, g, b]| {
            (u32::from(r) * 2126 + u32::from(g) * 7152 + u32::from(b) * 722) >= 1_280_000
        });
        let inherited = if light { 32 } else { 205 };
        Self {
            text: palette.text_fg.rgb().unwrap_or([inherited; 3]),
            muted: palette.muted_fg.rgb().unwrap_or([inherited; 3]),
            muted_style: palette.muted_fg.fg(""),
            contrast: if light { u8::MIN } else { u8::MAX },
        }
    }

    fn blend(&self, style: &str, strength: f32) -> Option<[u8; 3]> {
        let base = if !self.muted_style.is_empty() && style.contains(&self.muted_style) {
            self.muted
        } else {
            self.text
        };
        let tinted = base.map(|channel| {
            let delta = f32::from(self.contrast) - f32::from(channel);
            (f32::from(channel) + delta * strength).round() as u8
        });
        (tinted != base).then_some(tinted)
    }
}

fn shine_center(step: u32, cols: usize) -> Option<f32> {
    (1..=super::TEXT_ANIMATION_ACTIVE_STEPS)
        .contains(&step)
        .then(|| {
            let progress = (step - 1) as f32 / (super::TEXT_ANIMATION_ACTIVE_STEPS - 1) as f32;
            progress * (cols.saturating_sub(1) as f32 + 2.0 * SHINE_RADIUS) - SHINE_RADIUS
        })
}

/// Apply the moving highlight to glyphs while retaining the row's foreground styles.
fn shine_text(line: &str, center: f32, shine_from: usize, colors: &AnimationColors) -> String {
    tint_text(line, shine_from, |col, style| {
        let distance = (col as f32 - center).abs();
        let strength = (1.0 - (distance - 0.5).max(0.0) / (SHINE_RADIUS - 0.5)).max(0.0);
        let eased = strength * strength * (3.0 - 2.0 * strength);
        colors.blend(style, eased * SHINE_STRENGTH)
    })
}

fn tint_text(line: &str, from: usize, shade_at: impl Fn(usize, &str) -> Option<[u8; 3]>) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(line.len());
    let mut original_style = String::new();
    let mut chars = line.chars().peekable();
    let mut col: usize = 0;
    let mut previous: Option<[u8; 3]> = None;
    while let Some(c) = chars.next() {
        if c == '\n' {
            out.push(c);
            out.extend(chars);
            break;
        }
        if c == '\x1b' && chars.next_if_eq(&'[').is_some() {
            let start = out.len();
            out.push_str(E);
            out.push('[');
            for parameter in chars.by_ref() {
                out.push(parameter);
                if ('@'..='~').contains(&parameter) {
                    break;
                }
            }
            let style = &out[start..];
            if style == "\x1b[0m" {
                original_style.clear();
                previous = None;
            } else {
                original_style.push_str(style);
                if let Some([r, g, b]) = previous {
                    let _ = write!(out, "{E}[38;2;{r};{g};{b}m");
                }
            }
            continue;
        }
        let unit = next_unit(c, &mut chars);
        let width = cell_width(&unit);
        if width > 0 && col >= from && unit != " " {
            let color = shade_at(col, &original_style);
            if color != previous {
                if let Some([r, g, b]) = color {
                    let _ = write!(out, "{E}[38;2;{r};{g};{b}m");
                } else {
                    out.push_str("\x1b[0m");
                    out.push_str(&original_style);
                }
                previous = color;
            }
        }
        out.push_str(&unit);
        col += width;
    }
    out
}

fn framed_size(cols: usize, height: usize) -> Option<(usize, usize)> {
    if cols >= 4 && height >= 4 {
        Some((cols - 2, height - 2))
    } else {
        None
    }
}

fn frame_pane(frame: &str, cols: usize, height: usize, color: &str) -> String {
    let Some((inner_cols, inner_height)) = framed_size(cols, height) else {
        return clip_frame(frame, cols, height.saturating_sub(1));
    };
    let mut content = clip_frame(frame, inner_cols, inner_height);
    content = content
        .replace(&format!("{E}[H"), &format!("{E}[2;2H"))
        .replace('\n', &format!("\n{E}[2G"))
        .replace(
            &format!("{E}[{inner_cols}G"),
            &format!("{E}[{}G", inner_cols + 1),
        );

    let horizontal = "─".repeat(inner_cols);
    let mut out = content;
    out.push_str(&format!("{E}[1;1H{color}┌{horizontal}┐{E}[0m"));
    for row in 2..height {
        out.push_str(&format!("{E}[{row};1H{color}│{E}[0m"));
        out.push_str(&format!("{E}[{row};{cols}H{color}│{E}[0m"));
    }
    out.push_str(&format!("{E}[{height};1H{color}└{horizontal}┘{E}[0m"));
    out
}

fn pane_frame_color(
    palette: &Palette,
    focused: bool,
    tmux_active_border_fg: Option<Color>,
) -> String {
    if focused {
        tmux_active_border_fg
            .map(Ink::Typed)
            .unwrap_or(palette.accent_fg)
            .fg("")
    } else {
        palette.accent_fg.fg("")
    }
}

#[cfg(test)]
mod pane_frame_tests {
    use super::*;

    #[test]
    fn wide_characters_are_clipped_by_cells_not_chars() {
        // 6 ASCII cells + 4 wide characters (8 cells) = 14 cells in a 10-cell row.
        let clipped = clip_frame("ab cd 一二三四\nnext\n", 10, 5);
        let first = clipped.lines().next().unwrap();
        assert_eq!(first, "ab cd 一二");
        assert_eq!(cell_width(first), 10);
        assert!(clipped.contains("\nnext\n"));
        // A wide character that would straddle the edge is dropped, not split.
        let straddle = clip_frame("abc 一二三\n", 7, 5);
        assert_eq!(straddle.lines().next().unwrap(), "abc 一 ");
        assert_eq!(clip_width("一二三四", 6), "一二… ");
        assert_eq!(clip_width("一二", 4), "一二");
    }

    #[test]
    fn emoji_take_two_cells_including_presentation_sequences() {
        for emoji in ["\u{1F7E2}", "\u{1F004}", "\u{1F236}", "\u{2764}\u{FE0F}"] {
            assert_eq!(cell_width(emoji), 2, "{emoji:?}");
        }
        assert_eq!(
            cell_width("\u{2764}"),
            1,
            "text presentation heart is narrow"
        );
        // The sequence moves as one unit: it never fits a single free cell.
        let row = clip_frame("ab\u{2764}\u{FE0F}cd\n", 3, 5);
        assert_eq!(row.lines().next().unwrap(), "ab ");
        let row = clip_frame("ab\u{2764}\u{FE0F}cd\n", 4, 5);
        assert_eq!(row.lines().next().unwrap(), "ab\u{2764}\u{FE0F}");
        assert_eq!(clip_width("\u{1F7E2}\u{1F7E2}", 3), "\u{1F7E2}…");
    }

    #[test]
    fn zero_width_marks_do_not_count_as_cells() {
        assert_eq!(cell_width("e\u{0301}"), 1);
        assert_eq!(cell_width("\u{200D}"), 0);
        let row = clip_frame("e\u{0301}e\u{0301}e\u{0301}\n", 3, 5);
        assert_eq!(row.lines().next().unwrap(), "e\u{0301}e\u{0301}e\u{0301}");
        assert_eq!(clip_width("e\u{0301}", 2), "e\u{0301} ");
    }

    #[test]
    fn narrow_hint_keeps_help_and_settings_visible() {
        assert_eq!(
            fit_hint("? help · s settings · e nvim · o launchers", 26),
            "? help · s settings · …"
        );
    }

    #[test]
    fn narrow_search_hint_keeps_the_cancel_action_visible() {
        assert_eq!(
            fit_hint("↵ nav · ^u clear · esc clear", 26),
            "… · ^u clear · esc clear"
        );
    }

    #[test]
    fn whole_pane_frame_insets_content_and_uses_accent_foreground() {
        let color = "\x1b[38;5;33m";
        let frame = frame_pane(&format!("{E}[Htitle{E}[K\n{E}[8G▐{E}[K{E}[J"), 10, 5, color);
        assert!(frame.contains(&format!("{E}[2;2Htitle")), "{frame:?}");
        assert!(frame.contains(&format!("\n{E}[2G")), "{frame:?}");
        assert!(frame.contains(&format!("{E}[9G▐")), "{frame:?}");
        assert!(frame.contains(&format!("{E}[1;1H{color}┌────────┐{E}[0m")));
        assert!(frame.contains(&format!("{E}[2;1H{color}│{E}[0m")));
        assert!(frame.contains(&format!("{E}[2;10H{color}│{E}[0m")));
        assert!(frame.contains(&format!("{E}[5;1H{color}└────────┘{E}[0m")));
        assert!(frame.contains(&format!("{E}[4;10H{color}│{E}[0m")));
        assert!(!frame.contains("\x1b[48;") && !frame.contains("\x1b[49m"));
    }

    #[test]
    fn frame_color_uses_tmux_active_border_only_while_focused() {
        let palette = Palette::default();
        let tmux = Some(Color::Rgb(245, 169, 127));
        assert_eq!(
            pane_frame_color(&palette, false, tmux),
            palette.accent_fg.fg("")
        );
        assert_eq!(
            pane_frame_color(&palette, true, tmux),
            "\x1b[38;2;245;169;127m"
        );
        assert_eq!(
            pane_frame_color(&palette, true, None),
            palette.accent_fg.fg("")
        );
    }
}

pub(super) fn app_title() -> String {
    // The isolated renderer fixture child needs identical title geometry in
    // debug/release builds. Production builds have no test override.
    #[cfg(test)]
    if std::env::var_os("AGENMUX_THEME_TEST_CHILD").is_some() {
        return "agenmux dev (2000-01-01 00:00)".into();
    }
    if cfg!(debug_assertions) {
        format!(
            "agenmux dev ({})",
            option_env!("AGENMUX_BUILD_TIMESTAMP").unwrap_or("unknown")
        )
    } else {
        format!("agenmux {}", current_tag())
    }
}

/// Footer offer for a previous server's layout: the widest form that fits.
fn layout_banner(sessions: usize, agents: usize, restore: bool, width: usize) -> String {
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let keys = if restore {
        "R restore · x dismiss"
    } else {
        "x dismiss"
    };
    [
        format!(
            "Previous layout: {}, {} · {keys}",
            plural(sessions, "session"),
            plural(agents, "agent")
        ),
        if restore {
            "R restore layout · x dismiss".into()
        } else {
            "x dismiss layout".into()
        },
        keys.to_string(),
    ]
    .into_iter()
    .find(|text| text.chars().count() <= width)
    .unwrap_or_else(|| keys.chars().take(width).collect())
}

impl Sidebar {
    fn layout_banner(&self, width: usize) -> Option<String> {
        let prev = self.snapshot.as_ref()?.prev.as_ref()?;
        Some(layout_banner(
            prev.sessions.len(),
            prev.agents(),
            self.settings.settings.tmux_management_enabled,
            width,
        ))
    }

    fn frame_size(&self, cols: usize, height: usize) -> Option<(usize, usize)> {
        self.settings
            .settings
            .show_frame
            .then(|| framed_size(cols, height))
            .flatten()
    }

    fn outer_size(&self) -> (usize, usize) {
        self.daemon.as_ref().map_or_else(term_size, |d| d.size)
    }

    #[cfg(test)]
    pub(super) fn render_size(&self) -> (usize, usize) {
        let (cols, height) = self.outer_size();
        self.frame_size(cols, height).unwrap_or((cols, height))
    }

    /// "<first chord> <what>", or nothing when the action is unbound.
    pub(super) fn hint(&self, keys: &Keymap, action: Action, what: &str) -> String {
        key_hint(keys, action, what)
    }
    /// "q/esc back": overlays close on both the close and the reset key.
    pub(super) fn back_hint(&self) -> String {
        back_hint(&self.normal_keys, "back")
    }
    pub(super) fn hints(&self, parts: &[(Action, &str)]) -> String {
        join(
            &parts
                .iter()
                .map(|(action, what)| self.hint(&self.normal_keys, *action, what))
                .collect::<Vec<_>>(),
        )
    }
    /// Every chord of an action, "/"-joined: "Enter/l".
    pub(super) fn labels(&self, keys: &Keymap, action: Action, short: bool) -> String {
        keys[&action]
            .iter()
            .map(|c| c.label(short))
            .collect::<Vec<_>>()
            .join("/")
    }
    /// Down/up pairs: "j/k" (first pair) or "j/k ↓/↑" (all pairs).
    pub(super) fn nav_label(&self, short: bool, all: bool) -> String {
        nav_label(&self.normal_keys, short, all)
    }

    /// Agent name and/or its configured `AGENT_ICON`, per
    /// `display.agent_label`; an agent without an icon always shows its name.
    fn agent_label(&self, agent: &str) -> String {
        use crate::app_config::AgentLabel;
        let icon = self
            .confs
            .iter()
            .find(|c| c.name == agent)
            .map_or("", |c| c.icon.as_str());
        let icon = if self.settings.settings.glyphs.shows_icon(icon) {
            icon
        } else {
            ""
        };
        match self.settings.settings.agent_label {
            _ if icon.is_empty() => agent.to_string(),
            AgentLabel::IconText => format!("{icon} {agent}"),
            AgentLabel::Icon => icon.to_string(),
            AgentLabel::Text => agent.to_string(),
        }
    }

    /// Animation phase: frozen at the first frame when animation is off, so
    /// blinking states stay lit and the spinner stands still.
    fn phase(&self) -> u32 {
        if self.settings.settings.animate {
            self.tick
        } else {
            0
        }
    }

    /// Blinking states show on two ticks, then off for two.
    fn blink_on(&self) -> bool {
        (self.phase() / 2).is_multiple_of(2)
    }

    fn dot(&self, state: &str) -> String {
        let fg = self.palette.state_fg(state).fg("");
        let glyphs = self.settings.settings.glyphs;
        let glyph = match state {
            "blocked" | "done" if !self.blink_on() => return " ".into(),
            "working" if self.settings.settings.animate => {
                glyphs.set().spinner[(self.phase() % 8) as usize]
            }
            _ => glyphs.state(state),
        };
        format!("{fg}{glyph}{E}[0m")
    }

    fn fit_frame(
        &self,
        frame: &str,
        rows: &str,
        (cols, height): (usize, usize),
    ) -> (String, String) {
        let framed = self.frame_size(cols, height);
        let (render_cols, render_height) = framed.unwrap_or((cols, height));
        let cap = if render_cols == 0 {
            0
        } else if framed.is_some() {
            render_height
        } else if self.settings.settings.show_frame {
            render_height.saturating_sub(1)
        } else {
            render_height
        };
        let frame = if framed.is_some() {
            let color = pane_frame_color(
                &self.palette,
                self.plugin_selected,
                self.tmux_active_border_fg,
            );
            frame_pane(frame, cols, height, &color)
        } else {
            clip_frame(frame, cols, cap)
        };
        let rows: String = rows
            .lines()
            .take(cap.saturating_sub(1))
            .map(|r| format!("{r}\n"))
            .collect();
        // Callers map the rows below the title; the map also names the title
        // row, and the border above it when framed, so line y is screen row y.
        let lead = match cap {
            0 => "",
            _ if framed.is_some() => "-\n-\n",
            _ => "-\n",
        };
        let rows = format!("{lead}{rows}");
        // Restore the normal foreground after glyph/attribute resets, including
        // inside filled rows. Inherited dark foreground adds no bytes.
        (self.with_text_color(frame), rows)
    }

    fn with_text_color(&self, frame: String) -> String {
        let fg = self.palette.text_fg.fg("");
        if fg.is_empty() {
            frame
        } else {
            format!("{fg}{}", frame.replace("\x1b[0m", &format!("{E}[0m{fg}")))
        }
    }

    /// A mismatched mirror may have wrapped or scrolled the full frame, making
    /// absolute row addresses unsafe. A new reader also needs a full frame.
    fn can_patch(&self, size: (usize, usize)) -> bool {
        !self.last_frame.is_empty()
            && self.escape.is_empty()
            && self.daemon.as_ref().map_or_else(
                || !super::WINCH.load(std::sync::atomic::Ordering::Relaxed) && term_size() == size,
                |daemon| {
                    !self.mux.changes().layout && daemon.size == size && daemon.writers.fits(size)
                },
            )
    }

    fn write_patch(&mut self, frame: String) {
        if !frame.is_empty() {
            let frame = self.with_text_color(frame);
            if let Some(daemon) = &mut self.daemon {
                daemon.writers.emit_patch(&frame);
            } else {
                print!("{E}[?2026h{E}[?25l{frame}{E}[?2026l");
                let _ = std::io::stdout().flush();
            }
            self.animation_patched = true;
        }
    }

    /// Repaint the moving text without rebuilding the list between status ticks.
    pub(super) fn render_animated_rows(&mut self) -> bool {
        let Some(size) = self.animation_frame.as_ref().map(|frame| frame.size) else {
            return false;
        };
        if !self.can_patch(size) {
            return false;
        }
        let (cols, left) = self.patch_columns(size);
        let effects = TextEffects::new(self, cols);
        let mut frame = String::new();
        for row in &mut self.animation_frame.as_mut().unwrap().rows {
            let Some(animation) = row.animation else {
                continue;
            };
            let text = animation
                .apply(&row.text, &effects)
                .unwrap_or_else(|| row.text.clone());
            if text == row.last {
                continue;
            }
            row.last = text;
            row.append_patch(&mut frame, cols, left);
        }
        self.write_patch(frame);
        true
    }

    fn patch_columns(&self, (width, height): (usize, usize)) -> (usize, usize) {
        self.frame_size(width, height)
            .map_or((width, 1), |(cols, _)| (cols, 2))
    }

    fn patch_status_rows(&mut self, previous: &AnimationFrame) -> bool {
        let Some(current) = &self.animation_frame else {
            return false;
        };
        if previous.size != current.size
            || previous.chrome != current.chrome
            || previous.rows.len() != current.rows.len()
            || !self.can_patch(current.size)
        {
            return false;
        }
        let (cols, left) = self.patch_columns(current.size);
        let mut patch = String::new();
        for (old, row) in previous.rows.iter().zip(&current.rows) {
            if old.last != row.last {
                row.append_patch(&mut patch, cols, left);
            }
        }
        self.write_patch(patch);
        true
    }

    #[allow(clippy::type_complexity)]
    fn inventory_lines(
        &self,
        cols: usize,
        cursor: Option<usize>,
        accent: &str,
        muted: &str,
    ) -> (
        Vec<(String, String, usize, u8, Option<RowAnimation>)>,
        usize,
        usize,
    ) {
        let window_icon = self.palette.done_fg.fg("");
        let plain = self.settings.settings.glyphs == crate::app_config::Glyphs::Plain;
        let window_glyph = if plain { "▢" } else { "\u{eb7f}" };
        let marked = self.marked_set();
        let selected_bg = self.palette.selected_bg.bg();
        let mut lines = Vec::new();
        let (mut sel_top, mut sel_bot) = (0usize, 0usize);
        // `▼` open, `▶` collapsed. A collapsed `▶` takes the colour of the most
        // urgent status among its hidden agents, adding no width to the row;
        // it blinks by alternating with the accent rather than vanishing.
        let branch = |id: &str, in_branch: &dyn Fn(&crate::scan::PaneMeta) -> bool| {
            if !self.branch_collapsed(id) {
                return format!("{accent}▼");
            }
            let urgent = self
                .panes
                .iter()
                .filter(|pane| in_branch(pane))
                .filter_map(|pane| pane.agent_index.and_then(|i| self.rows.get(i)))
                .map(|row| row.state.as_str())
                .max_by_key(|state| match *state {
                    "blocked" => 3,
                    "done" => 2,
                    "working" => 1,
                    _ => 0,
                })
                .filter(|state| *state != "idle");
            let on = self.blink_on();
            match urgent {
                Some(state) if on => {
                    format!("{}▶{accent}", self.palette.state_fg(state).fg("1"))
                }
                _ => format!("{accent}▶"),
            }
        };
        // Rename edits the record's own name field; create grows the tree by
        // one placeholder row whose name the user is typing.
        let renaming = match &self.overlay {
            Some(Overlay::Rename { name, .. }) => Some(name),
            _ => None,
        };
        let creating = match &self.overlay {
            Some(Overlay::Create { target, name }) => Some((target, name)),
            _ => None,
        };
        let cursor = if creating.is_some() { None } else { cursor };
        let mut session_end = None;
        let header_mark = |selected: bool| {
            if selected {
                format!("{muted}❯{E}[0m ")
            } else {
                "  ".into()
            }
        };
        let width_of = |row: &str| {
            let mut chars = row.chars();
            let mut width = 0;
            while let Some(c) = chars.next() {
                if c == '\x1b' && chars.next() == Some('[') {
                    for parameter in chars.by_ref() {
                        if ('@'..='~').contains(&parameter) {
                            break;
                        }
                    }
                } else {
                    width += 1;
                }
            }
            width
        };
        for (ordinal, visible) in self.visible.iter().copied().enumerate() {
            let selected = Some(ordinal) == cursor;
            let is_marked = marked.contains(self.visible_id(visible));
            let (pane_i, header) = match visible {
                VisiblePane::Agent(_) => continue,
                VisiblePane::Session(i) => {
                    let pane = &self.panes[i];
                    let marker = branch(&pane.session_id, &|p| p.session_id == pane.session_id);
                    let name: String = match renaming.filter(|_| selected) {
                        Some(edit) => edit.display_clipped("▏", cols.saturating_sub(4)),
                        None => pane.session_name.chars().take(cols).collect(),
                    };
                    (i, format!("{}{marker} {name}{E}[0m", header_mark(selected)))
                }
                VisiblePane::Window(i) => {
                    let pane = &self.panes[i];
                    let marker = branch(&pane.window_id, &|p| p.window_id == pane.window_id);
                    let name = match renaming.filter(|_| selected) {
                        Some(edit) => edit.display_clipped("▏", cols.saturating_sub(6)),
                        None => pane.window_name.clone(),
                    };
                    (
                        i,
                        format!("  {}{marker} {name}{E}[0m", header_mark(selected)),
                    )
                }
                VisiblePane::Inventory(i) => (i, String::new()),
            };
            let pane = &self.panes[pane_i];
            if !header.is_empty() {
                let row_bg = if selected {
                    self.palette.pane_bg.bg()
                } else if is_marked {
                    selected_bg.clone()
                } else {
                    String::new()
                };
                if selected {
                    sel_top = lines.len();
                }
                // Headers are 2 when selected, 3 otherwise; rows are 1 or 0.
                lines.push((
                    format!("{}{E}[K\n", bar(&header, &row_bg, cols, width_of(&header))),
                    pane.pane.clone(),
                    ordinal + 1,
                    if selected { 2 } else { 3 },
                    None,
                ));
                if selected {
                    sel_bot = lines.len() - 1;
                }
                if creating
                    .as_ref()
                    .is_some_and(|(target, _)| target.session_id == pane.session_id)
                {
                    session_end = Some(lines.len());
                }
                continue;
            }
            if selected {
                sel_top = lines.len();
            }
            let agent = self.visible_agent_row(VisiblePane::Inventory(pane_i));
            let state = agent.map_or("idle", |row| row.state.as_str());
            let mark = if agent.is_some() {
                cursor_mark(&self.palette, selected, self.plugin_selected, state)
            } else {
                header_mark(selected)
            };
            // Headers reserve cursor-mark columns: sessions at 0, windows at 2,
            // panes under a window header at 4.
            let base = "  ";
            let prefix = "  ";
            // The editable field sits where the record's name is shown.
            let edit = renaming.filter(|_| selected);
            // Everything on the row before the editable name, so the edit field
            // can be clipped to keep its cursor on screen in a narrow pane.
            let lead = if let Some(row) = agent {
                let dot = self.dot(state);
                let label = self.agent_label(&row.agent);
                format!("{base}{mark}{prefix}{dot} {E}[1m{label}{E}[0m ")
            } else {
                let glyph = match pane.command.as_str() {
                    _ if plain => "▢",
                    "nvim" => "\u{f36f}",    // nf-linux-neovim
                    "lazygit" => "\u{e702}", // nf-dev-git
                    _ => "▢",
                };
                format!("{base}{mark}{prefix}{window_icon}{glyph}{E}[0m ")
            };
            // Agent rows show the working directory for session context, like
            // the agent-only view; a pane row shows its title when set, else
            // the command. The window name lives on the header row above it.
            let name = if let Some(row) = agent {
                &row.cwd
            } else if !pane.pane_title.is_empty() {
                &pane.pane_title
            } else {
                &pane.command
            };
            let field = match edit {
                Some(edit) => {
                    // Keep insertion cursor visible when the name exceeds pane width.
                    let room = cols.saturating_sub(width_of(&lead)).max(1);
                    format!("{accent}{}{E}[0m", edit.display_clipped("▏", room))
                }
                None => format!("{muted}{name}{E}[0m"),
            };
            let row = format!("{lead}{field}");
            let row_bg = match (agent, selected) {
                (Some(_), true) => self.palette.state_bg(state, self.plugin_selected),
                (None, true) => self.palette.pane_bg.bg(),
                _ if is_marked => selected_bg.clone(),
                _ => String::new(),
            };
            lines.push((
                format!("{}{E}[K\n", bar(&row, &row_bg, cols, width_of(&row))),
                pane.pane.clone(),
                ordinal + 1,
                u8::from(selected),
                edit.is_none()
                    .then(|| RowAnimation::for_state(state, base.len() + 2 + prefix.len() + 2))
                    .flatten(),
            ));
            if let Some(row) = agent.filter(|row| !row.title.is_empty()) {
                let title_prefix = "        ";
                let title: String = row
                    .title
                    .chars()
                    .take(cols.saturating_sub(title_prefix.chars().count() + 2))
                    .collect();
                let width = title_prefix.chars().count() + 2 + title.chars().count();
                let line = format!("{title_prefix}{muted}↳ {title}{E}[0m");
                lines.push((
                    format!("{}{E}[K\n", bar(&line, &row_bg, cols, width)),
                    pane.pane.clone(),
                    ordinal + 1,
                    u8::from(selected),
                    RowAnimation::for_state(state, 0),
                ));
            }
            if selected {
                sel_bot = lines.len() - 1;
            }
            if creating
                .as_ref()
                .is_some_and(|(target, _)| target.session_id == pane.session_id)
            {
                session_end = Some(lines.len());
            }
        }
        if let Some((target, name)) = creating {
            let (row, at) = match target.action {
                crate::input::SequenceAction::CreateSession => (
                    format!(
                        "{}{accent}▼ {}{E}[0m",
                        header_mark(true),
                        name.display_clipped("▏", cols.saturating_sub(4))
                    ),
                    lines.len(),
                ),
                _ => (
                    format!(
                        "  {}{window_icon}{window_glyph} {}{E}[0m",
                        header_mark(true),
                        name.display_clipped("▏", cols.saturating_sub(6))
                    ),
                    session_end.unwrap_or(lines.len()),
                ),
            };
            let bg = self.palette.pane_bg.bg();
            lines.insert(
                at,
                (
                    format!("{}{E}[K\n", bar(&row, &bg, cols, width_of(&row))),
                    "-".into(),
                    0,
                    0,
                    None,
                ),
            );
            sel_top = at;
            sel_bot = at;
        }
        (lines, sel_top, sel_bot)
    }

    pub(super) fn render(&mut self, force: bool) {
        self.animation_frame = None;
        self.render_list_or_overlay(force, None);
    }

    pub(super) fn render_status_tick(&mut self) {
        let previous = self.animation_frame.take();
        self.render_list_or_overlay(false, previous.as_ref());
    }

    fn render_list_or_overlay(&mut self, force: bool, previous: Option<&AnimationFrame>) {
        self.animated_text_visible = false;
        self.finished_visible = false;
        let size @ (cols, height) = self.outer_size();
        let (frame, rows) = self.render_view(size, true);
        if !force && previous.is_some_and(|previous| self.patch_status_rows(previous)) {
            return;
        }
        let patched = std::mem::take(&mut self.animation_patched);
        let force = force || self.last_frame.is_empty() || patched;
        // Keep the watched view's map for consumers of the existing runtime
        // file. Split-pane clicks use the map published with their own frame.
        if rows != self.last_rows && crate::pane_writers::write_rows(&self.rows_file, &rows).is_ok()
        {
            self.last_rows.clone_from(&rows);
        }
        if let Some(daemon) = &self.daemon {
            let mut frames = std::collections::HashMap::new();
            for other in daemon.writers.heights() {
                if other != height {
                    frames.insert(other, self.render_view((cols, other), false));
                }
            }
            self.last_frame.clone_from(&frame);
            frames.insert(height, (frame, rows));
            self.daemon.as_mut().unwrap().writers.emit(
                &frames,
                &std::mem::take(&mut self.escape),
                force,
            );
        } else if force || frame != self.last_frame {
            // Synchronized output keeps partial PTY writes off screen.
            print!("{E}[?2026h{E}[?25l{frame}{E}[?2026l");
            let _ = std::io::stdout().flush();
            self.last_frame = frame;
        }
    }

    fn render_view(
        &mut self,
        size @ (outer_cols, outer_rows): (usize, usize),
        primary: bool,
    ) -> (String, String) {
        let framed = self.frame_size(outer_cols, outer_rows);
        let inner = framed.unwrap_or(size);
        // Mutation prompts share the list viewport.
        if self
            .overlay
            .as_ref()
            .is_some_and(|overlay| !overlay.renders_inline())
        {
            let (text, rows) = self.render_overlay(inner, primary);
            return self.fit_frame(&text, &rows, size);
        }
        let (cols, trows) = inner;

        let muted = self.palette.muted_fg.fg("");
        let top_bar = TopBar::new(&self.palette, self.plugin_selected, self.header_inherited);
        let header_fg = top_bar.foreground("");
        let header_bg = top_bar.background();
        let accent = self.palette.accent_fg.fg("1");
        // Update notice rides the header. Nonempty contextual/update hints add
        // one row; vis records it so mouse coordinates stay exact.
        let (notice, notice_len, update_hint) = match &self.update {
            Some(t) => {
                let ready = if self.update_ready { " ready" } else { "" };
                let plain = format!(" ↑{}{ready}", t.trim_start_matches('v'));
                (
                    format!(" {muted}↑{}{ready}{E}[0m", t.trim_start_matches('v')),
                    plain.chars().count(),
                    self.hints(&[(Action::Versions, "update"), (Action::Search, "search")]),
                )
            }
            None => (String::new(), 0, String::new()),
        };
        let filtering = self.attention_filter || !self.search.query.trim().is_empty();
        let count = if filtering {
            let total = if self.settings.settings.show_all_panes {
                self.panes.len()
            } else {
                self.rows.len()
            };
            format!(
                " {}/{}",
                self.visible.iter().filter(|row| row.is_pane()).count(),
                total
            )
        } else {
            String::new()
        };
        let mut filter = if self.attention_filter {
            " [attention]".to_string()
        } else if self.search.active() {
            let width = cols.saturating_sub(notice_len + count.chars().count() + 2);
            format!(" /{}", self.search.display("▏", width))
        } else {
            String::new()
        };
        filter.push_str(&count);
        let filter: String = filter
            .chars()
            .take(cols.saturating_sub(notice_len))
            .collect();
        let filter_len = filter.chars().count();
        let title: String = app_title()
            .chars()
            .take(cols.saturating_sub(filter_len + notice_len))
            .collect();
        let title_len = title.chars().count();
        let nav = self.nav_label(true, false);
        let sequence_hint = join(
            &self
                .key_sequence
                .continuations(&self.settings.settings)
                .into_iter()
                .map(|(key, label)| format!("{key} {label}"))
                .collect::<Vec<_>>(),
        );
        let mut default_hints = vec![
            self.hint(&self.normal_keys, Action::Help, "help"),
            self.hint(&self.normal_keys, Action::Settings, "settings"),
        ];
        default_hints.push(update_hint.clone());
        if self.settings.settings.tmux_management_enabled {
            let mut prefixes = Vec::new();
            for launcher in self
                .settings
                .settings
                .quick_launchers
                .iter()
                .filter(|launcher| launcher.enabled)
            {
                if launcher.sequence.len() == 1 {
                    default_hints.push(format!("{} {}", launcher.sequence, launcher.label));
                } else if let Some(prefix) = launcher.sequence.chars().next() {
                    if !prefixes.contains(&prefix) {
                        prefixes.push(prefix);
                        default_hints.push(format!("{prefix} launchers"));
                    }
                }
            }
        }
        let default_hint = join(&default_hints);
        let marked = self.marked_ids().len();
        let selection_hint = (marked > 0 || self.range_anchor.is_some()).then(|| {
            let range = if self.range_anchor.is_some() {
                "-- RANGE -- "
            } else {
                ""
            };
            let mut parts = vec![format!("{range}{marked} selected"), "yy copy".into()];
            if self.settings.settings.tmux_management_enabled {
                parts.push("dd delete".into());
            }
            parts.push(self.hint(&self.normal_keys, Action::Reset, "clear"));
            join(&parts)
        });
        // The tree draws create and rename in place; only agent-only mode and
        // the delete confirmation use the cursor-row prompt.
        let inline = self
            .overlay
            .as_ref()
            .filter(|overlay| {
                !self.settings.settings.show_all_panes || matches!(overlay, Overlay::Confirm(_))
            })
            .and_then(Overlay::inline_prompt);
        let inline_hint = match &self.overlay {
            Some(Overlay::Confirm(_)) => Some("y delete · any other key cancels".to_string()),
            Some(Overlay::Create { .. }) => Some(join(&[
                self.hint(&self.search_keys, Action::Accept, "create"),
                self.hint(&self.search_keys, Action::Cancel, "cancel"),
            ])),
            Some(Overlay::Rename { .. }) => Some(join(&[
                self.hint(&self.search_keys, Action::Accept, "rename"),
                self.hint(&self.search_keys, Action::Cancel, "cancel"),
            ])),
            _ => None,
        };
        let flash = self
            .flash
            .as_ref()
            .filter(|(_, until)| std::time::Instant::now() < *until)
            .map(|(text, _)| text.clone());
        let hint = if let Some(inline_hint) = inline_hint {
            inline_hint
        } else if let Some(flash) = flash {
            flash
        } else if !sequence_hint.is_empty() {
            sequence_hint
        } else if self.search.editing {
            join(&[
                self.hint(&self.search_keys, Action::Accept, "nav"),
                self.hint(&self.search_keys, Action::Clear, "clear"),
                self.hint(&self.search_keys, Action::Cancel, "clear"),
            ])
        } else if let Some(selection_hint) = selection_hint {
            selection_hint
        } else if self.attention_filter {
            join(&[
                self.hint(&self.normal_keys, Action::Filter, "attention"),
                nav,
                self.hint(&self.normal_keys, Action::Reset, "clear"),
            ])
        } else if !self.search.query.trim().is_empty() {
            join(&[
                nav,
                self.hint(&self.normal_keys, Action::Jump, "open"),
                self.hint(&self.normal_keys, Action::Reset, "clear"),
            ])
        } else if let Some(banner) = self.layout_banner(cols.saturating_sub(2)) {
            banner
        } else {
            default_hint
        };
        let hint = fit_hint(&hint, cols.saturating_sub(2));
        let has_hint = !hint.is_empty();
        let cap = if framed.is_some() {
            trows
        } else if self.settings.settings.show_frame {
            trows.saturating_sub(1)
        } else {
            // The footer has no trailing newline, so it can use the physical
            // bottom row. Without a footer, keep a row clear to avoid scroll.
            trows.saturating_sub(usize::from(!has_hint))
        };
        let space = cap.saturating_sub(1 + usize::from(has_hint));
        let used = title_len + filter.chars().count() + notice_len;
        let hdr = header_bg.as_str();
        let hdr_pad = if header_bg.is_empty() {
            String::new()
        } else {
            " ".repeat(cols.saturating_sub(used))
        };
        // Preserve historical header bytes regardless of unrelated role overrides.
        // Only non-default header styles need restoration after the notice reset.
        let default_header = Palette::default();
        let notice = if self.palette.header_fg == default_header.header_fg
            && self.palette.header_bg == default_header.header_bg
        {
            notice
        } else {
            notice.replace(&format!("{E}[0m"), &format!("{E}[0m{hdr}{header_fg}"))
        };
        let mut frame = format!(
            "{E}[H{hdr}{header_fg}{E}[1m{title}{E}[22m{muted}{filter}{E}[22m{notice}{hdr_pad}{E}[0m{E}[K\n"
        );
        let header_end = frame.len();
        let mut painted_rows = Vec::new();
        let mut can_patch = primary && self.animating() && cols > 0;
        let mut vis = String::new();
        let cursor = self.cursor_row();
        let inventory_mode = self.settings.settings.show_all_panes;
        if inventory_mode && self.panes.is_empty() {
            if space > 0 {
                frame.push_str(&format!("{muted}no panes{E}[0m{E}[K\n"));
                vis.push_str("-\n");
            }
        } else if !inventory_mode && self.rows.is_empty() {
            if space > 0 {
                frame.push_str(&format!("{muted}no agents{E}[0m{E}[K\n"));
                vis.push_str("-\n");
            }
        } else if self.visible.is_empty() {
            let reset = self.normal_keys[&Action::Reset]
                .first()
                .map(|c| format!(" · {} shows all", c.label(false)))
                .unwrap_or_default();
            if space > 0 {
                frame.push_str(&format!("{muted}no matches{reset}{E}[0m{E}[K\n"));
                vis.push_str("-\n");
            }
        } else {
            // build selectable panes plus context, then window it
            let (mut lines, mut sel_top, mut sel_bot) = if inventory_mode {
                self.inventory_lines(cols, cursor, &accent, &muted)
            } else {
                (Vec::new(), 0usize, 0usize)
            };
            let mut session = "";
            let marked = self.marked_set();
            if !inventory_mode {
                for (n, visible) in self.visible.iter().copied().enumerate() {
                    let VisiblePane::Agent(row_i) = visible else {
                        continue;
                    };
                    let r = &self.rows[row_i];
                    let sess = r.loc.split(':').next().unwrap_or("");
                    if sess != session {
                        session = sess;
                        // clip to pane width — a wrapped header shifts every row
                        // below it and breaks the click→rows-file mapping
                        let sess_clipped: String = sess.chars().take(cols).collect();
                        lines.push((
                            format!("{accent}{sess_clipped}{E}[0m{E}[K\n"),
                            "-".into(),
                            0,
                            0,
                            None,
                        ));
                    }
                    if Some(n) == cursor {
                        sel_top = lines.len();
                    }
                    let selected = Some(n) == cursor;
                    let mark = cursor_mark(&self.palette, selected, self.plugin_selected, &r.state);
                    let dot = self.dot(&r.state);
                    let win = r.loc.split_once(':').map(|x| x.1).unwrap_or("");
                    let mut rest = format!("{win} {}", r.cwd);
                    let label = self.agent_label(&r.agent);
                    let agent_len = label.chars().count();
                    let avail = cols.saturating_sub(6 + agent_len);
                    if avail > 0 {
                        rest = rest.chars().take(avail).collect();
                    }
                    let row_bg = if selected {
                        self.palette.state_bg(&r.state, self.plugin_selected)
                    } else if marked.contains(r.pane.as_str()) {
                        self.palette.selected_bg.bg()
                    } else {
                        String::new()
                    };
                    let row = format!(" {mark}{dot} {E}[1m{label}{E}[0m {muted}{rest}{E}[0m");
                    let width = 6 + agent_len + rest.chars().count();
                    lines.push((
                        format!("{}{E}[K\n", bar(&row, &row_bg, cols, width)),
                        r.pane.clone(),
                        n + 1,
                        u8::from(selected),
                        RowAnimation::for_state(&r.state, 5),
                    ));
                    if !r.title.is_empty() {
                        let t: String = r.title.chars().take(cols.saturating_sub(7)).collect();
                        let line = format!("     {muted}↳ {t}{E}[0m");
                        let width = 7 + t.chars().count();
                        lines.push((
                            format!("{}{E}[K\n", bar(&line, &row_bg, cols, width)),
                            r.pane.clone(),
                            n + 1,
                            u8::from(selected),
                            RowAnimation::for_state(&r.state, 0),
                        ));
                    }
                    if Some(n) == cursor {
                        sel_bot = lines.len() - 1;
                    }
                }
            }
            // A mutation prompt shares the cursor row: the record keeps its
            // shape on the left, the prompt takes the right half.
            if let Some((prompt, error)) =
                inline.filter(|_| cursor.is_some() && sel_top < lines.len())
            {
                // Right half by default; a long prompt (a typed name) pushes
                // the record left and keeps its own tail, where typing happens.
                let mut prompt: String = prompt;
                // The list's scroll thumb occupies the last inner cell. Keep
                // the edit cursor clear of it, including with the pane frame.
                let prompt_cols = cols.saturating_sub(2);
                let max_prompt = prompt_cols.saturating_sub(4);
                if prompt.chars().count() > max_prompt {
                    let tail: String = prompt
                        .chars()
                        .rev()
                        .take(max_prompt.saturating_sub(1))
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    prompt = format!("…{tail}");
                }
                let half =
                    (prompt_cols / 2).min(prompt_cols.saturating_sub(prompt.chars().count() + 1));
                let text = lines[sel_top].0.trim_end_matches('\n');
                let text = text.strip_suffix(&format!("{E}[K")).unwrap_or(text);
                // bar() padded the row to the full width; drop that fill so the
                // clip sees the record, not trailing spaces.
                let text = text.strip_suffix(&format!("{E}[0m")).unwrap_or(text);
                let text = text.trim_end_matches(' ');
                let left = clip_width(text, half);
                let style = if error {
                    self.palette.error_fg.fg("1")
                } else if matches!(
                    &self.overlay,
                    Some(Overlay::Create { target, .. })
                        if target.action == crate::input::SequenceAction::CreateWindow
                ) {
                    self.palette.done_fg.fg("")
                } else {
                    self.palette.accent_fg.fg("1")
                };
                let merged = format!("{left}{E}[0m{style}{prompt}{E}[0m");
                let bg = match self.visible.get(self.sel.wrapping_sub(1)) {
                    Some(&row) if self.visible_agent_row(row).is_some() => self
                        .palette
                        .state_bg(self.visible_state(row), self.plugin_selected),
                    _ => self.palette.pane_bg.bg(),
                };
                lines[sel_top].0 = format!(
                    "{}{E}[K\n",
                    bar(&merged, &bg, cols, half + prompt.chars().count())
                );
                lines[sel_top].4 = None;
            }
            // cursor's session header gives context — drag it into view. An
            // inline prompt row (create placeholder, rename, confirm) is the
            // cursor for this purpose even when the list cursor is hidden.
            let prompt_row = self
                .overlay
                .as_ref()
                .is_some_and(|overlay| overlay.renders_inline());
            let mut scroll = self.scroll;
            if self.follow_selection && (cursor.is_some() || prompt_row) {
                if sel_top > 0 && lines[sel_top - 1].1 == "-" {
                    sel_top -= 1;
                }
                if space > 0 {
                    if sel_bot + 1 > scroll + space {
                        scroll = sel_bot + 1 - space;
                    }
                    if sel_top < scroll {
                        scroll = sel_top; // top wins when row + title exceed space
                    }
                }
            }
            if space > 0 {
                scroll = scroll.min(lines.len().saturating_sub(space));
            } else {
                scroll = 0;
            }
            if primary {
                self.scroll = scroll;
                // Each split viewport keeps following the selection until a
                // wheel event moves the shared scroll position manually.
                if self.daemon.is_none() {
                    self.follow_selection = false;
                }
            }
            let end = (scroll + space).min(lines.len());
            let overflow = lines.len() > space && space > 0 && cols > 0;
            let thumb_len = if overflow {
                space
                    .saturating_mul(space)
                    .checked_div(lines.len())
                    .unwrap_or(1)
                    .max(1)
            } else {
                0
            };
            let thumb_start = if overflow {
                scroll.saturating_mul(space - thumb_len) / lines.len().saturating_sub(space)
            } else {
                0
            };
            let effects = TextEffects::new(self, cols);
            for (row, (source, pane, index, selected, animation)) in
                lines[scroll..end].iter().enumerate()
            {
                let animation = animation.filter(|_| self.settings.settings.text_animations());
                self.animated_text_visible |= animation.is_some();
                self.finished_visible |= matches!(animation, Some(RowAnimation::FinishedPulse(_)));
                let highlighted = animation.and_then(|animation| animation.apply(source, &effects));
                let text = highlighted.as_ref().unwrap_or(source);
                let scrollbar = overflow.then(|| {
                    if (thumb_start..thumb_start + thumb_len).contains(&row) {
                        '▐'
                    } else {
                        '│'
                    }
                });
                if can_patch {
                    match source
                        .strip_suffix("\x1b[K\n")
                        .zip(text.strip_suffix("\x1b[K\n"))
                    {
                        Some((base, current)) if !base.contains(['\r', '\n', '\t']) => {
                            painted_rows.push(PaintedRow {
                                screen_row: row + 2 + usize::from(framed.is_some()),
                                animation,
                                text: base.to_string(),
                                last: current.to_string(),
                                scrollbar,
                            });
                        }
                        _ => can_patch = false,
                    }
                }
                if let Some(glyph) = scrollbar {
                    frame.push_str(text.trim_end_matches('\n'));
                    frame.push_str(&format!("{E}[{cols}G{E}[2m{glyph}{E}[0m\n"));
                } else {
                    frame.push_str(text);
                }
                if pane == "-" {
                    vis.push_str("-\n");
                } else {
                    vis.push_str(&format!("{pane}\t{index}\t{selected}\n"));
                }
            }
        }
        let footer_start = frame.len();
        if has_hint {
            for _ in vis.lines().count()..space {
                frame.push_str(&format!("{E}[K\n"));
                vis.push_str("-\n");
            }
            let footer = self.palette.accent_fg.fg("");
            frame.push_str(&format!("{footer}› {hint}{E}[0m{E}[K"));
            vis.push_str("-\n");
        }
        frame.push_str(&format!("{E}[J"));
        if can_patch && !painted_rows.is_empty() {
            self.animation_frame = Some(AnimationFrame {
                size: (outer_cols, outer_rows),
                chrome: format!("{}{}\n{vis}", &frame[..header_end], &frame[footer_start..]),
                rows: painted_rows,
            });
        }
        self.fit_frame(&frame, &vis, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_config::KeyChord;
    use crate::mux::tmux::Tmux;
    use crate::pane_writers::PaneWriters;
    use crate::scan::{PaneMeta, PaneRow};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use super::super::{new_sidebar, Daemon, MutationTarget, Overlay};
    use crate::input::{Key, SequenceAction};

    #[test]
    fn layout_banner_keeps_its_keys_at_sidebar_width() {
        assert_eq!(
            layout_banner(3, 1, true, 80),
            "Previous layout: 3 sessions, 1 agent · R restore · x dismiss"
        );
        assert_eq!(
            layout_banner(3, 5, true, 28),
            "R restore layout · x dismiss"
        );
        assert_eq!(layout_banner(3, 5, true, 24), "R restore · x dismiss");
        assert_eq!(layout_banner(1, 0, false, 28), "x dismiss layout");
    }

    fn row(pane: &str) -> PaneRow {
        PaneRow {
            pane: pane.into(),
            loc: "s:1.1".into(),
            agent: "pi".into(),
            state: "idle".into(),
            cwd: "repo".into(),
            title: String::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pane(
        session_id: &str,
        session_name: &str,
        window_id: &str,
        window_index: u32,
        window_name: &str,
        pane_id: &str,
        pane_index: u32,
        command: &str,
        agent_index: Option<usize>,
    ) -> PaneMeta {
        PaneMeta {
            pane: pane_id.into(),
            pane_index,
            pane_title: String::new(),
            command: command.into(),
            path: format!("/workspace/{window_name}"),
            window_id: window_id.into(),
            window_index,
            window_name: window_name.into(),
            session_id: session_id.into(),
            session_name: session_name.into(),
            agent_index,
        }
    }

    // Run the real renderer with a control connection isolated from every user
    // server. The child process owns TMUX, avoiding parallel-test env races.
    #[test]
    fn semantic_renderer_frames() {
        use std::process::Command;
        if std::env::var_os("AGENMUX_THEME_TEST_CHILD").is_none() {
            let socket =
                std::env::temp_dir().join(format!("agenmux-theme-{}.sock", std::process::id()));
            let socket = socket.to_str().unwrap();
            let state =
                std::env::temp_dir().join(format!("agenmux-theme-state-{}", std::process::id()));
            assert!(Command::new("tmux")
                .args([
                    "-S",
                    socket,
                    "-f",
                    "/dev/null",
                    "new-session",
                    "-d",
                    "-s",
                    "theme",
                    "/bin/bash",
                    "-c",
                    "sleep 120"
                ])
                .status()
                .unwrap()
                .success());
            let result = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "sidebar::render::tests::semantic_renderer_frames",
                    "--nocapture",
                ])
                .env("AGENMUX_THEME_TEST_CHILD", "1")
                .env("AGENMUX_RUNTIME_DIR", state.join("runtime"))
                .env("TMUX", format!("{socket},0,0"))
                .env("XDG_STATE_HOME", &state)
                // Pin the inherited header styles: the fixture was generated
                // against tmux's pre-3.8 default pane-active-border-style, and
                // tmux 3.8 changed that default to a theme-conditional format
                // that the tmux backend cannot read.
                .env(
                    "AGENMUX_TMUX_ACTIVE_BORDER_STYLE",
                    "#{?pane_in_mode,fg=yellow,#{?synchronize-panes,fg=red,fg=green}}",
                )
                .env("AGENMUX_TMUX_WINDOW_STYLE", "default")
                .output()
                .unwrap();
            let _ = Command::new("tmux")
                .args(["-S", socket, "kill-server"])
                .status();
            let _ = std::fs::remove_dir_all(&state);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let dir = std::env::temp_dir().join(format!("agenmux-theme-frames-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("target/release")).unwrap();
        std::fs::write(dir.join("target/release/.agenmux-tags"), "v9.9.9\nv0.0.1\n").unwrap();
        narrow_frames(&dir);
        // The fixture's first half is the agent-only, read-only sidebar.
        let file = crate::app_config::parse(
            "[display]\nshow_all_panes=false\n[tmux_management]\nenabled=false",
        )
        .unwrap();
        let settings = crate::app_config::resolve(&file, &Default::default()).unwrap();
        let mut sb = new_sidebar(
            Box::new(Tmux::connect().unwrap_or_else(|e| panic!("{e}"))),
            dir.clone(),
            dir.join("cache"),
            dir.join("rows"),
            String::new(),
            settings,
        );
        sb.daemon = Some(Daemon {
            keys_path: dir.join("keys"),
            keys_fd: -1,
            writers: PaneWriters::new(),
            size: (80, 40),
            seen_mirror: false,
            empty_ticks: 0,
            client: String::new(),
            generation: String::new(),
            started: Instant::now(),
            win_sizes: HashMap::new(),
            attached: String::new(),
        });
        assert!(sb.settings.settings.show_frame);
        assert_eq!(sb.render_size(), (78, 38));
        sb.rows = ["blocked", "working", "idle", "done"]
            .iter()
            .enumerate()
            .map(|(i, state)| {
                let mut r = row(&format!("%{}", i + 1));
                r.state = (*state).into();
                r.title = "Synthetic task".into();
                r
            })
            .collect();
        sb.visible = (0..4).map(VisiblePane::Agent).collect();
        let mut frames = String::new();
        for focused in [false, true] {
            sb.plugin_selected = focused;
            for selected in 1..=4 {
                sb.sel = selected;
                sb.active = format!("%{selected}");
                for (tick, text_animation_step) in [(0, 0), (2, 4), (7, 5)] {
                    sb.tick = tick;
                    sb.text_animation_step = text_animation_step;
                    sb.finished_fade = super::super::finished_fade(tick, super::super::STATUS_TICK);
                    sb.render(true);
                    frames.push_str(&format!(
                        "focus={focused} selected={selected} tick={tick}\n{}\nrows={}\n",
                        sb.last_frame
                            .replace(&app_title(), "agenmux TEST")
                            .escape_default(),
                        std::fs::read_to_string(&sb.rows_file)
                            .unwrap()
                            .escape_default()
                    ));
                }
            }
        }
        let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap();
        let peak = format!("{E}[38;2;218;218;218m");
        let peaks: Vec<_> = sb
            .last_frame
            .lines()
            .filter_map(|line| {
                line.find(&peak)
                    .map(|pos| ansi.replace_all(&line[..pos], "").chars().count())
            })
            .collect();
        assert_eq!(
            peaks.len(),
            2,
            "shine appears on the working item and its detail"
        );
        assert_eq!(peaks[0], peaks[1], "both lines share the same shine column");
        let working_prefix = format!("{E}[33m❯{E}[0m {E}[33m⠹{E}[0m ");
        let example = format!("{working_prefix}agent");
        let colors = AnimationColors::new(&sb.palette, false);
        let highlighted = shine_text(&example, 2.0, 4, &colors);
        assert!(highlighted.starts_with(&working_prefix));
        assert!(highlighted[working_prefix.len()..].contains("[38;2;"));
        let cached_rows: Vec<_> = sb
            .animation_frame
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .filter(|row| matches!(row.animation, Some(RowAnimation::Shine(_))))
            .map(|row| row.screen_row)
            .collect();
        let painted_rows: Vec<_> = sb
            .last_frame
            .lines()
            .enumerate()
            .filter_map(|(index, line)| line.contains(&peak).then_some(index + 2))
            .collect();
        assert_eq!(
            cached_rows, painted_rows,
            "patches include the frame's top inset"
        );
        sb.text_animation_step = 12;
        sb.tick = 2;
        sb.finished_fade = super::super::finished_fade(sb.tick, super::super::STATUS_TICK);
        assert!(!sb.blink_on());
        sb.render(true);
        let pulse_rows: Vec<_> = sb
            .animation_frame
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .filter(|row| matches!(row.animation, Some(RowAnimation::FinishedPulse(_))))
            .collect();
        assert_eq!(pulse_rows.len(), 2);
        for row in pulse_rows {
            assert!(row.last.contains("[38;2;202;202;202m"));
            assert_eq!(
                ansi.replace_all(&row.last, ""),
                ansi.replace_all(&row.text, "")
            );
        }
        let mut custom = sb.palette.clone();
        custom.text_fg = Ink::Typed(Color::Rgb(80, 100, 120));
        custom.muted_fg = Ink::Typed(Color::Rgb(100, 120, 140));
        let effects = TextEffects {
            center: Some(2.0),
            finished_strength: FINISHED_STRENGTH,
            colors: Some(AnimationColors::new(&custom, false)),
        };
        let icon_and_label = format!("{E}[32m⣿{E}[0m {E}[1m◆ codex{E}[0m");
        let pulse = RowAnimation::FinishedPulse(2);
        let label = pulse.apply(&icon_and_label, &effects).unwrap();
        assert!(label.contains(&format!("{E}[38;2;176;185;194m◆ codex")));
        assert!(label.starts_with(&format!("{E}[32m⣿")));
        let detail = format!("{}task{E}[0m", custom.muted_fg.fg(""));
        assert!(RowAnimation::FinishedPulse(0)
            .apply(&detail, &effects)
            .unwrap()
            .contains(&format!("{E}[38;2;185;194;203mtask")));
        let shine = RowAnimation::Shine(2);
        assert!(shine
            .apply(&icon_and_label, &effects)
            .unwrap()
            .contains(&format!("{E}[38;2;199;205;212m◆")));
        assert!(RowAnimation::Shine(0)
            .apply(&detail, &effects)
            .unwrap()
            .contains(&format!("{E}[38;2;205;212;218m")));
        custom.pane_bg = Ink::Typed(Color::Indexed(255));
        let light_colors = AnimationColors::new(&custom, false);
        assert_eq!(
            light_colors.blend("", FINISHED_STRENGTH),
            Some([36, 45, 54])
        );
        assert_eq!(
            light_colors.blend(&custom.muted_fg.fg(""), FINISHED_STRENGTH),
            Some([45, 54, 63])
        );
        assert_eq!(light_colors.blend("", SHINE_STRENGTH), Some([26, 32, 38]));
        let fade = |tick| super::super::finished_fade(tick, super::super::STATUS_TICK);
        assert!(fade(0) < fade(1) && fade(1) < fade(2));
        assert!(fade(2) > fade(3) && fade(3) > fade(4));
        sb.settings.settings.animate = false;
        sb.render(true);
        let steady_frame = sb.last_frame.clone();
        sb.text_animation_step = 4;
        sb.finished_fade = 50;
        sb.tick = 5;
        sb.render(true);
        assert_eq!(sb.last_frame, steady_frame);
        assert!(sb.animation_frame.is_none() && !sb.animated_text_visible && !sb.animating());
        sb.settings.settings.animate = true;
        // Text animations off on their own: rows stay steady and the text
        // timer stays idle, while the spinner and blink keep ticking.
        sb.settings.settings.animate_text = false;
        sb.text_animation_step = 0;
        sb.finished_fade = 0;
        sb.tick = 0;
        sb.render(true);
        let calm_text = sb.last_frame.clone();
        assert!(!sb.animated_text_visible && !sb.finished_visible);
        assert!(sb.animating(), "the spinner and blink still tick");
        let strip = |text: String| ansi.replace_all(&text, "").to_string();
        assert_eq!(strip(sb.dot("working")), SPIN[0].to_string());
        sb.tick = 1;
        assert_eq!(
            strip(sb.dot("working")),
            SPIN[1].to_string(),
            "the spinner turns"
        );
        sb.tick = 2;
        assert_eq!(strip(sb.dot("done")), " ", "done still blinks");
        sb.tick = 0;
        sb.text_animation_step = 4;
        sb.finished_fade = 200;
        sb.render(true);
        assert_eq!(sb.last_frame, calm_text, "no shine or pulse on row text");
        sb.settings.settings.animate_text = true;
        sb.tick = 7;
        sb.text_animation_step = 0;
        sb.finished_fade = 0;
        assert_animation_repaints(&mut sb);
        for mode in 0..7 {
            sb.search.query.clear();
            sb.attention_filter = false;
            sb.search.editing = false;
            sb.overlay = None;
            sb.update = None;
            match mode {
                0 => {
                    sb.search.query = "repo".into();
                    sb.search.editing = true;
                }
                1 => sb.attention_filter = true,
                2 => sb.update = Some("v9.9.9".into()),
                3 => sb.overlay = Some(Overlay::Help),
                4 => {
                    sb.overlay = Some(Overlay::Versions {
                        sel: 0,
                        chosen: None,
                    })
                }
                5 => sb.search.query = "absent".into(),
                _ => sb.rows.clear(),
            }
            sb.rebuild_visible(false);
            sb.render(true);
            frames.push_str(&format!(
                "mode={mode}\n{}\nrows={}\n",
                sb.last_frame
                    .replace(&app_title(), "agenmux TEST")
                    .escape_default(),
                std::fs::read_to_string(&sb.rows_file)
                    .unwrap()
                    .escape_default()
            ));
        }
        let false_frames = frames.clone();
        sb.settings.settings.show_all_panes = true;
        sb.config_show_all = true; // keep the toggle's config baseline in sync
        sb.adopted_show_all_panes = true;
        sb.rows = vec![PaneRow {
            pane: "%22".into(),
            loc: "work:2.2".into(),
            agent: "claude".into(),
            state: "working".into(),
            cwd: "repo".into(),
            title: "Implement sidebar tree".into(),
        }];
        sb.panes = vec![
            pane("$1", "work", "@1", 1, "editor", "%11", 1, "nvim", None),
            pane("$1", "work", "@2", 2, "server", "%21", 1, "npm", None),
            pane("$1", "work", "@2", 2, "server", "%22", 2, "node", Some(0)),
            pane("$2", "personal", "@3", 3, "shell", "%31", 1, "zsh", None),
        ];
        sb.search.query.clear();
        sb.attention_filter = false;
        sb.search.editing = false;
        sb.overlay = None;
        sb.update = None;
        sb.plugin_selected = true;
        sb.active = "%22".into();
        sb.active_session = "$1".into();
        sb.rebuild_visible(false);
        // Select the agent's pane row wherever it lands: every window header is
        // visible, so row ordinals depend on the tree, not on a fixed count.
        let agent_row = sb
            .visible
            .iter()
            .position(|row| matches!(row, VisiblePane::Inventory(i) if sb.panes[*i].pane == "%22"))
            .unwrap();
        sb.sel = agent_row + 1;
        sb.render(true);
        let selected_agent = sb
            .last_frame
            .lines()
            .find(|line| line.contains("claude"))
            .unwrap();
        let selected_title = sb
            .last_frame
            .lines()
            .find(|line| line.contains("Implement sidebar tree"))
            .unwrap();
        let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap();
        let collapsed_pane = sb
            .last_frame
            .lines()
            .find(|line| line.contains("nvim"))
            .unwrap();
        let parent_window = sb
            .last_frame
            .lines()
            .find(|line| line.contains("▼ server"))
            .unwrap();
        let expanded_pane = sb
            .last_frame
            .lines()
            .find(|line| line.contains("npm"))
            .unwrap();
        // Single-pane windows carry a header too, so their only pane is drawn
        // as a nested pane row like any other.
        let single_window_header = sb
            .last_frame
            .lines()
            .find(|line| line.contains("▼ editor"))
            .unwrap();
        let single_window_marker = format!("{}\u{f36f}", sb.palette.done_fg.fg(""));
        let parent_window_marker = format!("{}▼", sb.palette.accent_fg.fg("1"));
        let pane_marker = format!("{}▢", sb.palette.done_fg.fg(""));
        assert!(
            collapsed_pane.contains(&single_window_marker)
                && parent_window.contains(&parent_window_marker)
                && single_window_header.contains(&parent_window_marker)
                && expanded_pane.contains(&pane_marker),
            "window headers use session color; leaf windows and panes use done color"
        );
        assert_eq!(
            ansi.replace_all(single_window_header, ""),
            "    ▼ editor",
            "a single-pane window still gets a header row"
        );
        assert_eq!(
            ansi.replace_all(collapsed_pane, ""),
            "      \u{f36f} nvim",
            "an nvim pane swaps its window glyph for the Neovim icon"
        );
        let shell_pane = sb
            .last_frame
            .lines()
            .find(|line| ansi.replace_all(line, "").contains("▢ zsh"))
            .expect("a single-pane shell window shows its pane under a header");
        assert_eq!(
            ansi.replace_all(shell_pane, "").trim_end(),
            "      ▢ zsh",
            "other ordinary panes use the nested pane marker"
        );
        assert_eq!(
            ansi.replace_all(expanded_pane, ""),
            "      ▢ npm",
            "expanded ordinary panes use nested pane markers"
        );
        let selected_agent_plain = ansi.replace_all(selected_agent, "");
        let record = selected_agent_plain
            .strip_prefix("  ❯   ")
            .expect("selected expanded agent keeps hierarchy indentation");
        let after_status = record.chars().skip(1).collect::<String>();
        assert_eq!(
            after_status.trim_end(),
            " claude repo",
            "agent rows order status, agent name, then working directory"
        );
        assert!(
            selected_agent.contains(&format!(
                "{E}[0m{} {E}[1mclaude{E}[0m",
                sb.palette.state_bg("working", true)
            )),
            "agent name keeps its original non-muted color"
        );
        assert!(
            !ansi.replace_all(selected_agent, "").contains(" · repo"),
            "agent rows no longer use cwd as pane name"
        );
        let pane_bg = sb.palette.pane_bg.bg();
        assert!(
            [collapsed_pane, expanded_pane]
                .iter()
                .all(|pane| !pane.starts_with(&pane_bg)),
            "unselected ordinary pane rows stay transparent"
        );
        assert_eq!(
            ansi.replace_all(selected_agent, "").chars().count(),
            sb.render_size().0,
            "selected inventory agent background reaches the final column"
        );
        let selected_bg = sb.palette.state_bg("working", true);
        assert!(
            selected_title
                .replace(&format!("{E}[2G"), "")
                .starts_with(&selected_bg),
            "selected inventory description keeps cursor background"
        );
        let content_frame = sb.last_frame.split(&format!("{E}[1;1H")).next().unwrap();
        let plain_frame = ansi.replace_all(content_frame, "");
        assert!(
            ['├', '└', '│']
                .iter()
                .all(|glyph| !plain_frame.contains(*glyph)),
            "inventory hierarchy uses indentation without tree connectors"
        );
        assert!(
            ansi.replace_all(selected_title, "")
                .starts_with("        ↳ Implement sidebar tree"),
            "inventory description is indented beneath its pane"
        );
        let editor_row = sb
            .visible
            .iter()
            .position(|row| matches!(row, VisiblePane::Inventory(i) if sb.panes[*i].pane == "%11"))
            .unwrap();
        sb.select_index(editor_row + 1);
        sb.render(true);
        let selected_pane = sb
            .last_frame
            .lines()
            .find(|line| line.contains("nvim"))
            .unwrap();
        assert!(
            selected_pane
                .replace(&format!("{E}[2G"), "")
                .starts_with(&pane_bg)
                && ansi.replace_all(selected_pane, "").chars().count() == sb.render_size().0,
            "selected ordinary pane background spans the full row"
        );
        let pane_cursor = format!("{}❯", sb.palette.muted_fg.fg(""));
        assert!(
            selected_pane.contains(&pane_cursor),
            "selected ordinary pane cursor uses muted pane color"
        );
        let selected_agent_rows = std::fs::read_to_string(&sb.rows_file)
            .unwrap()
            .lines()
            .filter(|line| *line == format!("%22\t{}\t0", agent_row + 1))
            .count();
        assert_eq!(
            selected_agent_rows, 2,
            "agent row and description share click target"
        );

        // In-place rename: with management on, session and window rows are
        // selectable, and the record under the cursor turns into an edit field
        // preloaded at its own name position.
        sb.settings.settings.tmux_management_enabled = true;
        sb.rebuild_visible(false);
        let rename =
            |sb: &mut Sidebar, action, session_id: &str, window_id: &str, pane_id: &str| {
                sb.overlay = Some(Overlay::Rename {
                    target: MutationTarget {
                        action,
                        pane_id: pane_id.into(),
                        window_id: window_id.into(),
                        session_id: session_id.into(),
                        cwd: String::new(),
                        client: String::new(),
                    },
                    name: "EDITING".into(),
                });
            };
        // Session row (first visible) becomes "EDITING▏".
        sb.select_index(1);
        rename(&mut sb, SequenceAction::RenameSession, "$1", "@1", "%11");
        sb.render(true);
        let session_line = sb
            .last_frame
            .lines()
            .find(|line| ansi.replace_all(line, "").contains("EDITING"))
            .expect("session rename shows the edit field in place");
        assert_eq!(
            ansi.replace_all(session_line, "").trim_end(),
            "❯ ▼ EDITING▏",
            "session rename replaces the session name at its own position"
        );
        // A pane inside the expanded window edits at its command position.
        let node_row = sb
            .visible
            .iter()
            .position(|row| matches!(row, VisiblePane::Inventory(i) if sb.panes[*i].pane == "%22"))
            .unwrap();
        sb.select_index(node_row + 1);
        rename(&mut sb, SequenceAction::RenamePane, "$1", "@2", "%22");
        sb.render(true);
        assert!(
            sb.last_frame
                .lines()
                .any(|line| ansi.replace_all(line, "").contains("claude EDITING▏")),
            "pane rename edits at the command position, keeping agent name: {}",
            sb.last_frame
        );
        sb.overlay = None;
        sb.settings.settings.tmux_management_enabled = false;
        sb.rebuild_visible(false);

        // A pane in a split window shows its title when set, so a rename is
        // visible; the single-pane window shows its command under a header that
        // keeps the window name.
        sb.panes[1].pane_title = "renamed-pane".into();
        sb.rebuild_visible(false);
        sb.render(true);
        let npm_row = sb
            .last_frame
            .lines()
            .find(|line| line.contains("renamed-pane"))
            .expect("split-window pane shows its title");
        assert!(
            !npm_row.contains("npm"),
            "the titled pane replaces its command, not both: {npm_row}"
        );
        sb.panes[1].pane_title.clear();

        sb.panes[3].command = "lazygit".into();
        sb.render(true);
        let lazygit_pane = sb
            .last_frame
            .lines()
            .find(|line| line.contains("\u{e702}"))
            .unwrap();
        assert_eq!(
            ansi.replace_all(lazygit_pane, "").trim_end(),
            "      \u{e702} lazygit",
            "a lazygit pane swaps its window glyph for the git icon"
        );
        sb.panes[3].command = "zsh".into();

        // AGENT_ICON prefixes the agent name in both views and counts toward
        // row width; the tests above cover the icon-less name-only rows.
        let icon_conf = dir.join("claude.conf");
        std::fs::write(&icon_conf, "AGENT_ICON=\"◆\"\n").unwrap();
        let confs = std::mem::replace(
            &mut sb.confs,
            vec![crate::conf::load_conf(&icon_conf).unwrap()],
        );
        let agent_line = |sb: &Sidebar| {
            let line = sb
                .last_frame
                .lines()
                .find(|line| line.contains("claude"))
                .unwrap();
            ansi.replace_all(line, "")
                .trim_start_matches(' ')
                .to_string()
        };
        use crate::app_config::AgentLabel;
        for (label, expected, absent) in [
            (AgentLabel::Icon, "◆ repo", "claude"),
            (AgentLabel::Text, "claude repo", "◆"),
        ] {
            sb.settings.settings.agent_label = label;
            sb.render(true);
            let plain = ansi.replace_all(&sb.last_frame, "").to_string();
            let line = plain.lines().find(|line| line.contains("repo")).unwrap();
            assert!(
                line.contains(expected) && !line.contains(absent),
                "{label:?} agent label: {line}"
            );
        }
        // Plain glyphs drop non-ASCII icons and give each state an ASCII
        // shape; turning animation off freezes blink and spinner.
        use crate::app_config::Glyphs;
        sb.settings.settings.agent_label = AgentLabel::IconText;
        sb.settings.settings.glyphs = Glyphs::Plain;
        sb.render(true);
        let plain = ansi.replace_all(&sb.last_frame, "").to_string();
        let line = plain.lines().find(|line| line.contains("repo")).unwrap();
        assert!(
            line.contains("claude") && !line.contains('◆'),
            "plain glyphs drop the icon: {line}"
        );
        assert!(
            !plain.contains(['\u{f36f}', '\u{e702}', '\u{eb7f}']),
            "{plain}"
        );
        let dot = |sb: &Sidebar, state| ansi.replace_all(&sb.dot(state), "").to_string();
        let tick = sb.tick;
        sb.tick = 2; // the blink's off phase
        assert_eq!(dot(&sb, "blocked"), " ", "blocked blinks while animating");
        assert_eq!(dot(&sb, "working"), "-");
        sb.settings.settings.animate = false;
        for (state, glyph) in [
            ("blocked", "!"),
            ("done", "*"),
            ("idle", "."),
            ("working", ">"),
        ] {
            assert_eq!(dot(&sb, state), glyph, "steady {state}");
        }
        sb.settings.settings.glyphs = Glyphs::Rich;
        assert_eq!(dot(&sb, "done"), "⣿", "done stays lit without blinking");
        assert_eq!(dot(&sb, "working"), "⣾", "the spinner stands still");
        assert!(!sb.animating(), "no ticks without animation");
        sb.settings.settings.animate = true;
        sb.tick = tick;
        for all_panes in [true, false] {
            sb.settings.settings.show_all_panes = all_panes;
            sb.rebuild_visible(false);
            for size in [(80, 40), (20, 40)] {
                sb.daemon.as_mut().unwrap().size = size;
                sb.render(true);
                let line = agent_line(&sb);
                assert!(
                    line.contains("◆ claude"),
                    "icon precedes agent name (all_panes={all_panes}): {line}"
                );
                let rows_line = sb
                    .last_frame
                    .lines()
                    .find(|line| line.contains("claude"))
                    .unwrap();
                assert!(
                    ansi.replace_all(rows_line, "").chars().count() <= sb.render_size().0 + 2,
                    "icon row clips to the pane width (all_panes={all_panes}, {size:?})"
                );
            }
        }
        sb.daemon.as_mut().unwrap().size = (80, 40);
        sb.settings.settings.show_all_panes = true;
        sb.confs = confs;
        sb.rebuild_visible(false);

        // The "." toggle flips the live view between agents and the full tree.
        assert!(sb.settings.settings.show_all_panes);
        sb.toggle_all_panes();
        assert!(!sb.settings.settings.show_all_panes);
        sb.render(true);
        assert!(
            !sb.last_frame.contains("editor"),
            "agent-only view drops ordinary panes: {}",
            sb.last_frame
        );
        sb.toggle_all_panes();
        assert!(sb.settings.settings.show_all_panes);
        // Toggle off, then simulate a config refresh (which re-resolves the
        // unchanged config value into settings) — the live toggle must survive.
        sb.toggle_all_panes();
        assert!(!sb.settings.settings.show_all_panes);
        sb.settings.settings.show_all_panes = sb.config_show_all; // refresh restores config
        sb.sync_panes_view();
        assert!(
            !sb.settings.settings.show_all_panes,
            "a config refresh must not revert the live . toggle"
        );
        // Editing the config value itself (differs from the tracked baseline)
        // clears the override and wins.
        let edited = !sb.config_show_all;
        sb.settings.settings.show_all_panes = edited;
        sb.sync_panes_view();
        assert!(
            sb.settings.settings.show_all_panes == edited && sb.panes_override.is_none(),
            "an edited config value overrides the live toggle"
        );
        // Animation frames leave an unchanged rows map alone; the hierarchy
        // below changes the rows, and its fixture proves the rewrite.
        sb.render(true);
        std::fs::write(&sb.rows_file, "sentinel").unwrap();
        sb.tick += 1;
        sb.render(true);
        sb.tick -= 1;
        assert_eq!(std::fs::read_to_string(&sb.rows_file).unwrap(), "sentinel");
        sb.settings.settings.show_all_panes = true;
        sb.config_show_all = true;
        sb.panes_override = None;
        sb.adopted_show_all_panes = true;
        sb.rebuild_visible(false);

        sb.select_index(4);
        sb.render(true);
        frames.push_str(&format!(
            "all-panes hierarchy\n{}\nrows={}\n",
            sb.last_frame
                .replace(&app_title(), "agenmux TEST")
                .escape_default(),
            std::fs::read_to_string(&sb.rows_file)
                .unwrap()
                .escape_default()
        ));

        // Collapsible branches: work{editor, server{npm, node(agent)}},
        // personal{shell}. Headers are cursor stops even without management.
        {
            use crate::input::Key;
            let management = sb.settings.settings.tmux_management_enabled;
            sb.settings.settings.tmux_management_enabled = false;
            sb.rebuild_visible(false);
            let plain = |sb: &mut Sidebar| {
                sb.render(true);
                ansi.replace_all(&sb.last_frame, "").to_string()
            };
            assert_eq!(
                sb.visible.len(),
                9,
                "every window header is a selectable row"
            );
            assert!(std::fs::read_to_string(&sb.rows_file)
                .unwrap()
                .contains("%21\t4\t2"));
            sb.select_index(1);
            let open = sb.visible.len();
            sb.dispatch_key(Key::Select(4));
            sb.dispatch_key(Key::Select(4));
            assert_eq!(
                (sb.sel, sb.visible.len()),
                (4, open),
                "clicks only select a header"
            );
            sb.dispatch_key(Key::Open(4));
            assert!(sb.visible.len() < open, "a double click folds the header");
            sb.dispatch_key(Key::Open(4));
            assert_eq!((sb.sel, sb.visible.len()), (4, open), "and opens it again");
            sb.select_index(5);
            sb.dispatch_key(Key::Left);
            assert_eq!(sb.sel, 4, "h on a pane steps out to its window header");
            sb.dispatch_key(Key::Left);
            assert_eq!(sb.visible.len(), 7, "h on an open header collapses it");
            assert!(
                sb.animating(),
                "a working agent under a collapsed header keeps ticks running"
            );
            let tick = sb.tick;
            let tinted = format!("{}▶", sb.palette.working_fg.fg("1"));
            let header_tinted = |sb: &Sidebar| {
                sb.last_frame
                    .lines()
                    .any(|line| line.contains(&tinted) && line.contains("server"))
            };
            // The tint blinks: on for two ticks, then the plain accent.
            sb.tick = 0;
            let frame = plain(&mut sb);
            assert!(frame.contains("▶ server"), "{frame}");
            assert!(
                header_tinted(&sb),
                "a collapsed header tints ▶ with its hidden working agent"
            );
            sb.tick = 2;
            plain(&mut sb);
            assert!(!header_tinted(&sb), "the tint blinks off");
            sb.tick = tick;
            assert!(
                !frame
                    .lines()
                    .any(|line| line.contains("▶ server") && line.contains(|c| SPIN.contains(&c))),
                "the tint adds no glyph to the header"
            );
            sb.dispatch_key(Key::Right);
            assert_eq!(sb.visible.len(), 9);
            assert!(plain(&mut sb).contains("▼ server"));
            sb.dispatch_key(Key::Left);
            sb.dispatch_key(Key::Jump);
            assert_eq!(sb.visible.len(), 9, "Enter/l on a header unfolds it");
            sb.dispatch_key(Key::Jump);
            assert_eq!(
                (sb.visible.len(), sb.sel),
                (9, 4),
                "Enter/l on an open header stays put instead of jumping"
            );
            sb.select_index(5);
            sb.dispatch_key(Key::ToggleBranch);
            assert_eq!(
                (sb.visible.len(), sb.sel),
                (7, 4),
                "Space on a pane folds its branch and keeps the cursor on it"
            );
            sb.select_index(1);
            sb.dispatch_key(Key::ToggleBranch);
            assert_eq!(sb.visible.len(), 4, "a collapsed session hides its windows");
            assert!(plain(&mut sb).contains("▶ work"));
            sb.search.query = "npm".into();
            sb.rebuild_visible(false);
            assert!(
                plain(&mut sb).contains("▢ npm"),
                "search reveals matches under collapsed branches"
            );
            sb.search.query.clear();
            sb.rebuild_visible(false);
            assert_eq!(sb.visible.len(), 4, "search leaves collapse state intact");
            sb.dispatch_key(Key::ExpandAll);
            assert_eq!(sb.visible.len(), 9);
            sb.dispatch_key(Key::CollapseAll);
            assert_eq!(sb.visible.len(), 2);
            sb.dispatch_key(Key::ExpandAll);
            sb.settings.settings.tmux_management_enabled = management;
            sb.rebuild_visible(false);
            sb.select_index(4);
        }

        for (label, query, attention_filter) in [
            ("session query", "work", false),
            ("window query", "server", false),
            ("pane query", "%21", false),
            ("agent query", "claude", false),
            ("attention filter", "ignored", true),
            ("absent query", "absent", false),
        ] {
            sb.search.query = query.into();
            sb.attention_filter = attention_filter;
            sb.rebuild_visible(false);
            sb.render(true);
            if label == "pane query" {
                let plain = ansi.replace_all(&sb.last_frame, "");
                assert!(
                    plain.lines().any(|line| line.contains("▼ server"))
                        && plain.lines().any(|line| line.trim_end().ends_with("▢ npm")),
                    "a physical multi-pane window stays expanded after filtering"
                );
            }
            if label == "absent query" {
                assert!(sb.last_frame.contains("no matches"));
                assert!(!sb.last_frame.contains("work") && !sb.last_frame.contains("personal"));
            }
            frames.push_str(&format!(
                "all-panes {label}\n{}\nrows={}\n",
                sb.last_frame
                    .replace(&app_title(), "agenmux TEST")
                    .escape_default(),
                std::fs::read_to_string(&sb.rows_file)
                    .unwrap()
                    .escape_default()
            ));
        }
        sb.search.query.clear();
        sb.attention_filter = false;
        sb.rebuild_visible(false);

        sb.panes.push(pane(
            "$2",
            "personal",
            "@4",
            4,
            "linked",
            "%22",
            1,
            "node",
            Some(0),
        ));
        sb.rebuild_visible(false);
        sb.plugin_selected = false;
        sb.active_session = "$2".into();
        assert_eq!(
            sb.cursor_row(),
            Some(10),
            "active linked pane prefers active session"
        );
        sb.select_index(11);
        assert_eq!(sb.sel_occurrence.as_ref().unwrap().session_id, "$2");
        sb.panes.retain(|pane| pane.window_id != "@4");
        sb.rebuild_visible(false);
        assert_eq!(sb.sel, 6, "selection falls back to the physical pane");
        assert_eq!(sb.sel_occurrence.as_ref().unwrap().session_id, "$1");
        sb.panes.retain(|pane| pane.pane != "%22");
        sb.rebuild_visible(false);
        assert_eq!(sb.sel, 6, "selection keeps the nearest valid ordinal");
        assert_eq!(sb.sel_pane, "%31");

        sb.plugin_selected = true;
        sb.panes.clear();
        sb.rebuild_visible(false);
        sb.render(true);
        frames.push_str(&format!(
            "all-panes empty\n{}\nrows={}\n",
            sb.last_frame
                .replace(&app_title(), "agenmux TEST")
                .escape_default(),
            std::fs::read_to_string(&sb.rows_file)
                .unwrap()
                .escape_default()
        ));

        let fixture = std::fs::read_to_string("tests/fixtures/sidebar/dark.frames").unwrap();
        if std::env::var_os("AGENMUX_UPDATE_FIXTURES").is_none() {
            assert!(
                fixture.starts_with(&false_frames),
                "false-mode fixture prefix changed"
            );
        }
        if std::env::var_os("AGENMUX_UPDATE_FIXTURES").is_some() {
            std::fs::write("tests/fixtures/sidebar/dark.frames", &frames).unwrap();
        }
        assert_eq!(
            frames,
            std::fs::read_to_string("tests/fixtures/sidebar/dark.frames").unwrap()
        );
        sb.settings.settings.show_all_panes = false;
        sb.rebuild_visible(false);
        themed_frames(&mut sb);
        custom_key_hints(&mut sb);
        versions_close_keys(&mut sb);
        overlay_click_rows(&mut sb);
        multi_selection(&mut sb);
        recently_closed_confirmation(&mut sb);
        if let Some(output) = std::env::var_os("AGENMUX_THEME_VISUAL_DIR") {
            visual_frames(&mut sb, &PathBuf::from(output));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn narrow_frames(dir: &std::path::Path) {
        let file = crate::app_config::parse(
            "[display]\nshow_all_panes=false\nanimate=false\nglyphs='plain'\n[tmux_management]\nenabled=false",
        )
        .unwrap();
        let settings = crate::app_config::resolve(&file, &Default::default()).unwrap();
        let mut sb = new_sidebar(
            Box::new(crate::mux::fake::FakeMux::default()),
            dir.to_path_buf(),
            dir.join("narrow-cache"),
            dir.join("narrow-rows"),
            String::new(),
            settings,
        );
        sb.update = None;
        sb.plugin_selected = true;
        for (i, (state, name)) in [
            ("blocked", "中文資料庫同步服務"),
            ("working", "👩‍💻🧪テストランナー"),
            ("idle", "e\u{301} 문"),
            ("done", "日本語ビルド"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("%{}", i + 1);
            sb.panes.push(pane(
                "$1",
                "demo",
                "@1",
                1,
                "agents",
                &id,
                (i + 1) as u32,
                "pi",
                Some(i),
            ));
            let mut agent = row(&id);
            agent.loc = format!("demo:1.{}", i + 1);
            agent.state = state.into();
            agent.cwd = name.into();
            sb.rows.push(agent);
        }
        sb.rebuild_visible(false);
        sb.select_index(1);
        sb.dispatch_key(Key::Mark);
        sb.select_index(3);
        sb.dispatch_key(Key::Mark);
        sb.select_index(2);
        assert_eq!(sb.marked_ids(), ["%1", "%3"]);

        let mut frames = Vec::new();
        for (cols, height) in [(30, 24), (20, 10), (10, 3)] {
            sb.scroll = 0;
            for (label, overlay) in [("sidebar", None), ("help", Some(Overlay::Help))] {
                sb.overlay = overlay;
                let (frame, rows) = sb.render_view((cols, height), true);
                let frame = frame.replace('\x1b', "\\e").replace(" \n", "\\x20\n");
                let rows = rows.trim_end().replace('\t', " ").replace('\n', " | ");
                frames.push(format!("{label} {cols}x{height}\n{frame}\nrows: {rows}\n"));
            }
        }

        let frames = frames.join("\n");
        let fixture = "tests/fixtures/sidebar/narrow.frames";
        if std::env::var_os("AGENMUX_UPDATE_FIXTURES").is_some() {
            std::fs::write(fixture, &frames).unwrap();
        }
        assert_eq!(frames, std::fs::read_to_string(fixture).unwrap());
    }

    fn assert_animation_repaints(sb: &mut Sidebar) {
        use std::io::{ErrorKind, Read};
        use std::os::unix::fs::OpenOptionsExt;

        let runtime = crate::mux::runtime_dir();
        std::fs::create_dir_all(&runtime).unwrap();
        let path = crate::pane_writers::frame_path(&runtime, "%100");
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let mut reader = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .unwrap();
        let mut read_frame = || {
            let mut frame = String::new();
            let error = reader.read_to_string(&mut frame).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::WouldBlock);
            frame
        };
        let mut pane = crate::mux::SidebarPane {
            pane: "%100".into(),
            w: 80,
            h: 40,
            ..Default::default()
        };
        let writers = &mut sb.daemon.as_mut().unwrap().writers;
        writers.reconcile([(pane.pane.clone(), pane.h)]);
        assert!(writers.measure(std::slice::from_ref(&pane)));

        sb.tick = 0;
        sb.render(true);
        assert!(read_frame().contains("\x1b[2;2H"));
        let rows_map = std::fs::read(&sb.rows_file).unwrap();

        sb.tick = 1;
        sb.render_status_tick();
        let spinner = read_frame();
        assert!(spinner.contains(SPIN[1]));
        assert_eq!(spinner.matches('H').count(), 1, "only the spinner row");
        assert!(!spinner.contains("\x1b[2;2H"));

        sb.text_animation_step = 5;
        assert!(sb.render_animated_rows());
        let shine = read_frame();
        assert!(shine.contains("[38;2;"));
        assert_eq!(shine.matches('H').count(), 2, "working row and detail");
        sb.text_animation_step = 13;
        assert!(sb.render_animated_rows());
        assert!(!read_frame().is_empty(), "restore the normal text colors");
        sb.text_animation_step = 14;
        assert!(sb.render_animated_rows());
        assert!(read_frame().is_empty(), "blank padding needs no repaint");
        assert_eq!(std::fs::read(&sb.rows_file).unwrap(), rows_map);

        pane.h -= 1;
        assert!(sb.daemon.as_mut().unwrap().writers.measure(&[pane]));
        assert!(!sb.render_animated_rows());
        sb.tick = 2;
        sb.render_status_tick();
        assert!(read_frame().contains("\x1b[2;2H"));
        sb.daemon.as_mut().unwrap().writers.clear();
        std::fs::remove_file(path).unwrap();
        sb.tick = 7;
        sb.text_animation_step = 0;
    }

    /// `v`/`V` over the all-panes tree: toggles, a range that follows the
    /// cursor both ways, hidden and closed records, and bulk `dd`/`yy`.
    fn multi_selection(sb: &mut Sidebar) {
        sb.settings.settings.show_all_panes = true;
        sb.settings.settings.tmux_management_enabled = true;
        sb.overlay = None;
        sb.search.query.clear();
        sb.plugin_selected = true;
        sb.rows = vec![row("%22")];
        sb.panes = vec![
            pane("$1", "work", "@1", 1, "editor", "%11", 1, "nvim", None),
            pane("$1", "work", "@2", 2, "server", "%21", 1, "npm", None),
            pane("$1", "work", "@2", 2, "server", "%22", 2, "node", Some(0)),
            pane("$2", "personal", "@3", 3, "shell", "%31", 1, "zsh", None),
        ];
        sb.rebuild_visible(false);
        // $1, @1 editor, %11, @2 server, %21, %22, $2, @3 shell, %31
        assert_eq!(sb.visible.len(), 9);
        let at = |sb: &mut Sidebar, row: usize, key: Key| {
            sb.select_index(row);
            sb.dispatch_key(key);
        };
        at(sb, 3, Key::Mark);
        at(sb, 5, Key::Mark);
        assert_eq!(
            sb.marked_ids(),
            ["%11", "%21"],
            "v builds a gapped selection"
        );
        at(sb, 3, Key::Mark);
        assert_eq!(sb.marked_ids(), ["%21"], "v again drops only that record");
        sb.dispatch_key(Key::AllStates);
        assert!(sb.marked_ids().is_empty(), "esc clears the selection");

        at(sb, 9, Key::Mark);
        at(sb, 4, Key::MarkRange);
        assert_eq!(
            sb.marked_ids(),
            ["@2", "%31"],
            "the range starts at its anchor"
        );
        sb.dispatch_key(Key::Down);
        sb.dispatch_key(Key::Down);
        assert_eq!(sb.marked_ids(), ["@2", "%21", "%22", "%31"]);
        sb.dispatch_key(Key::Up);
        assert_eq!(
            sb.marked_ids(),
            ["@2", "%21", "%31"],
            "moving back shrinks it"
        );
        sb.dispatch_key(Key::Up);
        sb.dispatch_key(Key::Up);
        assert_eq!(
            sb.marked_ids(),
            ["%11", "@2", "%31"],
            "and crosses the anchor"
        );
        sb.render(true);
        assert!(sb.last_frame.contains("-- RANGE -- 3 selected"));
        sb.dispatch_key(Key::MarkRange);
        for _ in 0..3 {
            sb.dispatch_key(Key::Down);
        }
        assert_eq!(
            sb.marked_ids(),
            ["%11", "@2", "%31"],
            "V again ends the range"
        );

        sb.render(true);
        let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap();
        let line = |sb: &Sidebar, text: &str| {
            sb.last_frame
                .lines()
                .find(|line| ansi.replace_all(line, "").contains(text))
                .unwrap()
                .replace(&format!("{E}[2G"), "")
        };
        let tint = sb.palette.selected_bg.bg();
        assert!(
            line(sb, "nvim").starts_with(&tint),
            "selected pane is tinted"
        );
        assert!(
            line(sb, "server").starts_with(&tint),
            "selected window is tinted"
        );
        assert!(
            !line(sb, "npm").starts_with(&tint),
            "unselected rows are not"
        );
        assert!(line(sb, "repo").starts_with(&sb.palette.state_bg("idle", true)));
        assert!(sb.last_frame.contains("3 selected · yy copy · dd delete"));

        sb.search.query = "absent".into();
        sb.rebuild_visible(false);
        assert_eq!(sb.marked_ids().len(), 3, "hidden records stay selected");
        sb.search.query.clear();
        sb.rebuild_visible(false);
        let closed = sb.panes.pop().unwrap();
        assert_eq!(sb.marked_ids(), ["%11", "@2"], "closed records drop out");
        sb.panes.push(closed);

        sb.marked = ["$1", "%21", "@2", "%31"].map(String::from).into();
        sb.delete_marked(&sb.marked_ids(), "client".into());
        let Some(Overlay::Confirm(targets)) = &sb.overlay else {
            panic!("bulk dd asks first");
        };
        assert_eq!(
            targets.iter().map(|t| t.action).collect::<Vec<_>>(),
            [SequenceAction::DeleteSession, SequenceAction::DeleteWindow],
            "children of a selected session go with it"
        );
        assert_eq!(
            sb.overlay.as_ref().and_then(Overlay::inline_prompt),
            Some(("delete 2 selected? y/N".into(), true))
        );
        sb.dispatch_key(Key::Other);
        assert!(sb.overlay.is_none());
        assert_eq!(sb.marked_ids().len(), 4, "cancel keeps the selection");

        sb.marked = ["%31", "@2"].map(String::from).into();
        sb.copy_reference(None);
        assert_eq!(
            crate::mux::tmux::command(&["show-buffer"]).unwrap_or_default(),
            "tmux window @2\ntmux pane %31",
            "yy copies the selection in tree order"
        );
        assert!(sb.marked_ids().is_empty(), "a command ends the selection");

        sb.settings.settings.show_all_panes = false;
        sb.rebuild_visible(false);
        at(sb, 1, Key::Mark);
        sb.settings.settings.show_all_panes = true;
        sb.rebuild_visible(false);
        assert_eq!(sb.marked_ids(), ["%22"], "agent rows select their pane");
        sb.clear_marks();
    }

    // Optional, synthetic-only private tmux screen inspection. The production
    // binary's activation/snapshot path is separately exercised in plugin.rs.
    fn visual_frames(sb: &mut Sidebar, output: &std::path::Path) {
        use std::process::Command;
        std::fs::create_dir_all(output).unwrap();
        for base in ["light", "terminal"] {
            let file = crate::app_config::parse(&format!("[theme]\nbase='{base}'")).unwrap();
            sb.palette = Palette::resolve(file.theme.as_ref().unwrap());
            sb.rows = ["blocked", "working", "idle", "done"]
                .iter()
                .enumerate()
                .map(|(i, state)| {
                    let mut r = row(&format!("%{}", i + 1));
                    r.state = (*state).into();
                    r.title = "Synthetic task".into();
                    r
                })
                .collect();
            sb.visible = (0..4).map(VisiblePane::Agent).collect();
            sb.sel = 2;
            sb.active = "%2".into();
            sb.plugin_selected = true;
            sb.tick = 0;
            sb.search.query.clear();
            sb.attention_filter = false;
            sb.search.editing = false;
            sb.update = Some("v9.9.9".into());
            sb.overlay = None;
            sb.daemon.as_mut().unwrap().size = (80, 40);
            sb.render(true);
            let result = Command::new("tmux")
                .args([
                    "new-window",
                    "-d",
                    "-P",
                    "-F",
                    "#{pane_id}",
                    "-n",
                    "theme-preview",
                    "/bin/bash",
                    "-c",
                    "printf '%s' \"$1\"; exec sleep 30",
                    "_",
                    &sb.last_frame,
                ])
                .output()
                .unwrap();
            assert!(result.status.success());
            let pane = String::from_utf8(result.stdout).unwrap();
            let pane = pane.trim();
            let mut captured = String::new();
            for _ in 0..50 {
                let result = Command::new("tmux")
                    .args(["capture-pane", "-p", "-e", "-t", pane])
                    .output()
                    .unwrap();
                assert!(result.status.success());
                captured = String::from_utf8(result.stdout).unwrap();
                if captured.contains("Synthetic task") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(captured.contains("Synthetic task"));
            if base == "light" {
                assert!(captured.contains("38;2;32;32;32"));
                assert!(captured.contains("48;2;255;240;204"));
            } else {
                assert!(!captured.contains("48;2;") && !captured.contains("48;5;"));
            }
            // Normalize the build timestamp before retaining scratch evidence.
            std::fs::write(
                output.join(format!("{base}.capture")),
                captured.replace(&app_title(), "agenmux TEST"),
            )
            .unwrap();
            assert!(Command::new("tmux")
                .args(["kill-pane", "-t", pane])
                .status()
                .unwrap()
                .success());
        }
    }

    /// Escape backs out of the version picker like q does, and its hint says so.
    fn versions_close_keys(sb: &mut Sidebar) {
        let settings =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        sb.normal_keys = settings.normal.clone();
        sb.daemon.as_mut().unwrap().size = (80, 40);
        for key in [Key::AllStates, Key::Close] {
            sb.overlay = Some(Overlay::Versions {
                sel: 0,
                chosen: None,
            });
            sb.last_frame.clear();
            sb.render(true);
            assert!(sb.last_frame.contains("q/esc back"), "{}", sb.last_frame);
            sb.dispatch_key(key.clone());
            assert!(sb.overlay.is_none(), "{key:?} leaves the picker open");
        }
    }

    fn recently_closed_confirmation(sb: &mut Sidebar) {
        use crate::snapshot::{self, Closed, Session, Snapshot, Store};
        let file = crate::app_config::parse("[tmux_management]\nenabled=true\nconfirm_delete=false\n[keys.normal]\njump=['Tab']\nsearch=['?']\nhelp=[]\nreset=['x']\nclose=['z']\n").unwrap();
        let saved_settings = sb.settings.settings.clone();
        let saved_keys = sb.normal_keys.clone();
        let saved_store = sb.snapshot.take();
        sb.settings.settings = crate::app_config::resolve(&file, &Default::default()).unwrap();
        sb.normal_keys = sb.settings.settings.normal.clone();
        sb.daemon.as_mut().unwrap().size = (120, 40);
        let identity = sb.mux.identity().unwrap();
        let path = snapshot::path(&identity.name).unwrap();
        let closed = |id: &str, name: &str| Closed {
            id: id.into(),
            time: 1,
            session: Session {
                id: id.into(),
                name: name.into(),
                ..Default::default()
            },
        };
        let entries = vec![
            closed("$1001", "other"),
            closed("$1002", "match-one"),
            closed("$1003", "match-two"),
        ];
        snapshot::write(
            &path,
            &Snapshot {
                server: identity.server.clone(),
                closed: entries.clone(),
                ..Default::default()
            },
        )
        .unwrap();
        sb.snapshot = Store::open(sb.mux.as_mut());
        assert!(sb.snapshot.is_some());
        let open = |sb: &mut Sidebar, query: &str, sel| {
            let search = super::super::ui::Search {
                query: query.into(),
                ..Default::default()
            };
            sb.overlay = Some(Overlay::Undo {
                sel,
                entries: sb.snapshot.as_ref().unwrap().closed(),
                search,
                forget: None,
            });
        };
        let disk_ids = |sb: &Sidebar| {
            sb.snapshot
                .as_ref()
                .unwrap()
                .closed()
                .into_iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>()
        };
        open(sb, "", 0);
        sb.render(true);
        assert!(
            sb.last_frame.contains("Tab restore") && sb.last_frame.contains("? search"),
            "{}",
            sb.last_frame
        );
        assert!(!sb.last_frame.contains("/ search"));
        open(sb, "match", 1);
        sb.render(true);
        assert!(
            sb.last_frame.contains("? refine") && sb.last_frame.contains("z/x clear"),
            "{}",
            sb.last_frame
        );
        let before = std::fs::read(&path).unwrap();
        for cancel in [
            Key::AllStates,
            Key::Text("n".into()),
            Key::Down,
            Key::Search,
            Key::Jump,
            Key::Select(0),
            Key::Open(0),
            Key::Sequence('d', None),
        ] {
            sb.dispatch_key(Key::Sequence('d', None));
            assert!(sb.overlay_editing());
            sb.render(true);
            assert!(
                sb.last_frame.contains("forget session match-two? y/N"),
                "{}",
                sb.last_frame
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
            sb.dispatch_key(cancel);
            assert!(!sb.overlay_editing());
            let Some(Overlay::Undo {
                sel,
                entries,
                search,
                forget,
            }) = &sb.overlay
            else {
                panic!("cancel must keep list open")
            };
            assert_eq!(*sel, 1);
            assert_eq!(entries.len(), 3);
            assert_eq!(search.query.value(), "match");
            assert!(forget.is_none());
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        // The prompt row sits under the title: visible in a short, narrow
        // pane, with the label clipped before `y/N` is.
        sb.dispatch_key(Key::Sequence('d', None));
        sb.daemon.as_mut().unwrap().size = (24, 4);
        sb.render(true);
        assert!(
            sb.last_frame.contains("forget session ") && sb.last_frame.contains("…? y/N"),
            "{}",
            sb.last_frame
        );
        sb.daemon.as_mut().unwrap().size = (120, 40);
        // Confirm through the same fixed editor decoder used in popup mode.
        use std::os::fd::AsRawFd;
        let (mut writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        writer.write_all(b"y").unwrap();
        let key = crate::input::read_search_key(reader.as_raw_fd(), crate::input::settings_keys());
        sb.dispatch_key(key);
        assert!(!sb.overlay_editing());
        assert_eq!(disk_ids(sb), ["$1001", "$1002"]);
        let Some(Overlay::Undo { sel, entries, .. }) = &sb.overlay else {
            panic!("confirm keeps list open")
        };
        assert_eq!(*sel, 0);
        assert_eq!(entries.len(), 2);
        sb.dispatch_key(Key::Sequence('d', None));
        sb.dispatch_key(Key::Text("y".into()));
        assert_eq!(disk_ids(sb), ["$1001"]);
        sb.dispatch_key(Key::Sequence('d', None));
        assert!(
            !sb.overlay_editing(),
            "no matches must not enter confirmation"
        );
        open(sb, "", 0);
        // A reload that turns management off disarms a pending forget.
        sb.dispatch_key(Key::Sequence('d', None));
        assert!(sb.overlay_editing());
        sb.settings.settings.tmux_management_enabled = false;
        sb.dispatch_key(Key::Text("y".into()));
        assert_eq!(disk_ids(sb), ["$1001"]);
        sb.dispatch_key(Key::Sequence('d', None));
        assert!(!sb.overlay_editing());
        sb.render(true);
        assert!(!sb.last_frame.contains("d forget"));
        sb.settings.settings.tmux_management_enabled = true;
        sb.normal_keys
            .get_mut(&Action::Jump)
            .unwrap()
            .push(KeyChord::Printable(b'd'));
        sb.dispatch_key(Key::Sequence('d', None));
        assert!(!sb.overlay_editing(), "bound d must not forget");
        sb.render(true);
        assert!(!sb.last_frame.contains("d forget"));
        sb.normal_keys.get_mut(&Action::Jump).unwrap().pop();
        sb.dispatch_key(Key::Sequence('d', None));
        sb.dispatch_key(Key::Text("y".into()));
        assert!(disk_ids(sb).is_empty());
        let Some(Overlay::Undo { sel, entries, .. }) = &sb.overlay else {
            panic!("empty list stays open")
        };
        assert_eq!(*sel, 0);
        assert!(entries.is_empty());
        sb.dispatch_key(Key::Sequence('d', None));
        assert!(!sb.overlay_editing());
        let _ = std::fs::remove_file(&path);
        sb.snapshot = saved_store;
        sb.settings.settings = saved_settings;
        sb.normal_keys = saved_keys;
        sb.overlay = None;
    }

    /// Every list overlay publishes click rows on the screen rows they name.
    fn overlay_click_rows(sb: &mut Sidebar) {
        use crate::snapshot::{Closed, Session};
        let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap();
        let closed = |name: &str, time| Closed {
            id: name.into(),
            time,
            session: Session {
                name: name.into(),
                ..Session::default()
            },
        };
        sb.settings.settings.show_frame = true;
        sb.daemon.as_mut().unwrap().size = (80, 40);
        for (overlay, rows) in [
            (
                Overlay::Versions {
                    sel: 0,
                    chosen: None,
                },
                vec![(0, "auto-update")],
            ),
            (
                Overlay::Undo {
                    sel: 1,
                    entries: vec![closed("alpha", 3 * 86_400), closed("beta", 86_400)],
                    search: Default::default(),
                    forget: None,
                },
                vec![(0, "alpha"), (1, "beta")],
            ),
        ] {
            sb.overlay = Some(overlay);
            sb.last_frame.clear();
            sb.render(true);
            let plain = ansi.replace_all(&sb.last_frame, "").to_string();
            let screen: Vec<_> = plain.lines().collect();
            let map = std::fs::read_to_string(&sb.rows_file).unwrap();
            for (index, label) in rows {
                // The framed map leads with the border row the frame text lacks.
                let line = map
                    .lines()
                    .position(|line| line == format!("=\t{index}\t0"))
                    .unwrap_or_else(|| panic!("no click row {index}: {map}"));
                assert!(screen[line - 1].contains(label), "{line}: {plain}\n{map}");
            }
        }
        sb.overlay = None;
    }

    /// Split mode installs the user's chords into the tmux tables, so its help
    /// and hints must name those. The daemon decodes its FIFO with the protocol
    /// defaults, which must not leak back into what the sidebar advertises.
    fn custom_key_hints(sb: &mut Sidebar) {
        assert!(sb.daemon.is_some(), "this covers the daemon render path");
        let file = crate::app_config::parse(
            "[keys.normal]\ndown = ['n']\nup = ['e']\njump = ['Tab']\nclose = []\n",
        )
        .unwrap();
        let settings = crate::app_config::resolve(&file, &Default::default()).unwrap();
        sb.normal_keys = settings.normal.clone();
        sb.search_keys = settings.search.clone();
        sb.rows = vec![row("%1")];
        sb.rows[0].state = "working".into();
        sb.visible = vec![VisiblePane::Agent(0)];
        sb.sel = 1;
        sb.search.query.clear();
        sb.search.editing = false;

        sb.overlay = Some(Overlay::Help);
        sb.render(true);
        let help = sb.last_frame.clone();
        assert!(help.contains("n/e"), "{help}");
        assert!(help.contains("Tab"), "{help}");
        assert!(!help.contains("j/k"), "{help}");
        // An unbound action leaves no row behind rather than a stale default.
        assert!(!help.contains("close sidebar"), "{help}");
        assert!(help.contains("jump to agent"), "{help}");
        assert!(!help.contains("cc"), "{help}");
        sb.settings.settings.tmux_management_enabled = true;
        sb.last_frame.clear();
        sb.render(true);
        let help = sb.last_frame.clone();
        for entry in ["gg", "cc", "cs", "dd"] {
            assert!(help.contains(entry), "missing {entry}: {help}");
        }
        sb.normal_keys
            .get_mut(&Action::Down)
            .unwrap()
            .push(KeyChord::Printable(b'c'));
        sb.last_frame.clear();
        sb.render(true);
        let overridden_help = sb.last_frame.clone();
        assert!(!overridden_help.contains("cc"), "{overridden_help}");
        assert!(!overridden_help.contains("cs"), "{overridden_help}");
        sb.normal_keys.get_mut(&Action::Down).unwrap().pop();
        sb.overlay = None;
        sb.key_sequence.push(
            'c',
            None,
            Instant::now(),
            Duration::from_secs(1),
            &sb.settings.settings,
        );
        sb.render(true);
        assert!(
            sb.last_frame.contains("c create window"),
            "{}",
            sb.last_frame
        );
        assert!(
            sb.last_frame.contains("s create session"),
            "{}",
            sb.last_frame
        );
        let saved_palette = sb.palette.clone();
        let saved_panes = sb.panes.clone();
        let saved_visible = sb.visible.clone();
        let saved_glyphs = sb.settings.settings.glyphs;
        sb.panes = vec![pane("$2", "s", "@4", 1, "shell", "%1", 1, "sh", Some(0))];
        let file =
            crate::app_config::parse("[theme.colors]\naccent_fg = 100\ndone_fg = 111").unwrap();
        sb.palette = Palette::resolve(file.theme.as_ref().unwrap());
        use crate::app_config::Glyphs;
        for (show_all, glyphs, window_label) in [
            (false, Glyphs::Rich, "\u{eb7f}"),
            (true, Glyphs::Rich, "\u{eb7f}"),
            (false, Glyphs::Plain, "▢"),
            (true, Glyphs::Plain, "▢"),
        ] {
            sb.settings.settings.show_all_panes = show_all;
            sb.settings.settings.glyphs = glyphs;
            sb.rebuild_visible(false);
            for (action, color) in [
                (SequenceAction::CreateSession, sb.palette.accent_fg.fg("1")),
                (SequenceAction::CreateWindow, sb.palette.done_fg.fg("")),
            ] {
                for name in ["", "dev"] {
                    sb.overlay = Some(Overlay::Create {
                        target: MutationTarget {
                            action,
                            pane_id: "%7".into(),
                            window_id: "@4".into(),
                            session_id: "$2".into(),
                            cwd: "/tmp/work".into(),
                            client: "client-a".into(),
                        },
                        name: name.into(),
                    });
                    sb.render(true);
                    let label = if show_all {
                        if action == SequenceAction::CreateSession {
                            "▼"
                        } else {
                            window_label
                        }
                    } else if action == SequenceAction::CreateSession {
                        "new session:"
                    } else {
                        "new window:"
                    };
                    assert!(
                        sb.last_frame
                            .contains(&format!("{color}{label} {name}▏{E}[0m")),
                        "{action:?}, show_all={show_all}: {}",
                        sb.last_frame
                    );
                }
            }
        }
        sb.palette = saved_palette;
        sb.panes = saved_panes;
        sb.visible = saved_visible;
        sb.settings.settings.glyphs = saved_glyphs;
        sb.settings.settings.show_all_panes = false;
        sb.overlay = None;
        sb.key_sequence.clear();
        sb.overlay = Some(Overlay::Help);
        sb.settings.settings.show_all_panes = true;
        sb.render(true);
        assert!(sb.last_frame.contains("jump to pane"), "{}", sb.last_frame);
        sb.settings.settings.show_all_panes = false;

        sb.overlay = None;
        sb.attention_filter = true;
        sb.rebuild_visible(false);
        sb.render(true);
        let footer = sb.last_frame.clone();
        assert!(footer.contains("n/e"), "{footer}");
        assert!(!footer.contains("j/k"), "{footer}");
        sb.attention_filter = false;

        let active_file = crate::app_config::parse(
            "[tmux_management]\nenabled=true\n[quick_launchers.terminal]\nsequence='ot'\nlabel='terminal'\ncommand='fish'",
        )
        .unwrap();
        sb.settings.settings =
            crate::app_config::resolve(&active_file, &Default::default()).unwrap();
        sb.normal_keys = sb.settings.settings.normal.clone();
        sb.search_keys = sb.settings.settings.search.clone();
        sb.overlay = Some(Overlay::Help);
        sb.render(true);
        let help = sb.last_frame.clone();
        let help_plain = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]")
            .unwrap()
            .replace_all(&help, "");
        for (sequence, label) in [
            ("o", "optional launchers"),
            ("oe", "nvim"),
            ("og", "lazygit"),
            ("ot", "terminal"),
        ] {
            assert!(
                help_plain
                    .lines()
                    .any(|line| line.starts_with(sequence) && line.contains(label)),
                "missing {sequence} {label}: {help_plain}"
            );
        }
        sb.overlay = None;
        sb.key_sequence.clear();
        sb.render(true);
        let launcher_footer = sb.last_frame.clone();
        assert!(launcher_footer.contains("o launch"), "{launcher_footer}");
        assert!(!launcher_footer.contains("oe nvim"), "{launcher_footer}");
        assert!(launcher_footer.contains("s settings"), "{launcher_footer}");
        assert!(!launcher_footer.contains("og lazygit"), "{launcher_footer}");
        let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap();
        let plain = ansi.replace_all(&launcher_footer, "");
        let lines: Vec<_> = plain.lines().collect();
        assert_eq!(lines.len(), 38, "{plain}");
        assert!(!lines[1].contains("o launch"), "hint leaked above the list");
        let footer_line = launcher_footer
            .lines()
            .find(|line| line.contains("› ? help · s settings"))
            .unwrap();
        let footer_content = footer_line.split(&format!("{E}[J")).next().unwrap();
        let footer_plain = ansi.replace_all(footer_content, "");
        assert!(
            footer_plain.starts_with("› ? help · s settings · "),
            "help and settings are the first hints: {footer_content}"
        );
        assert!(
            footer_plain.contains("o launchers") && !footer_plain.contains("nvim"),
            "other launcher hints follow settings: {footer_content}"
        );
        assert_eq!(ansi.replace_all(footer_content, "").chars().count(), 35);
        assert!(
            footer_content
                .replace(&format!("{E}[2G"), "")
                .starts_with(&sb.palette.accent_fg.fg("")),
            "footer uses the theme accent foreground: {footer_content:?}"
        );
        assert!(
            !footer_content.contains("\x1b[48;") && !footer_content.contains("\x1b[49m"),
            "footer has no background fill: {footer_content:?}"
        );
        let rows = std::fs::read_to_string(&sb.rows_file).unwrap();
        assert_eq!(rows.lines().count(), 39, "{rows}");
        assert_eq!(
            rows.lines().take(2).collect::<Vec<_>>(),
            ["-", "-"],
            "border and header rows are not clickable"
        );
        assert_eq!(
            rows.lines().last(),
            Some("-"),
            "footer must not be clickable"
        );

        sb.settings.settings.show_frame = false;
        assert_eq!(sb.render_size(), (80, 40));
        sb.render(true);
        let unframed: Vec<_> = sb.last_frame.lines().collect();
        assert_eq!(unframed.len(), 40, "{}", sb.last_frame);
        assert!(unframed.last().unwrap().contains("s settings"));
        assert!(!sb.last_frame.contains('┌') && !sb.last_frame.contains('└'));
        let unframed_rows = std::fs::read_to_string(&sb.rows_file).unwrap();
        assert_eq!(unframed_rows.lines().count(), 40, "{unframed_rows}");
        assert_eq!(
            unframed_rows.lines().next(),
            Some("-"),
            "the header row is not clickable"
        );
        sb.settings.settings.show_frame = true;
        sb.render(true);

        sb.daemon.as_mut().unwrap().size = (80, 3);
        sb.rows.clear();
        sb.rebuild_visible(false);
        sb.render(true);
        let short = ansi.replace_all(&sb.last_frame, "");
        let short_lines: Vec<_> = short.lines().collect();
        assert_eq!(short_lines.len(), 2, "{short}");
        assert!(short_lines[1].contains("› ? help"), "{short}");

        sb.key_sequence.push(
            'o',
            None,
            Instant::now(),
            Duration::from_secs(1),
            &sb.settings.settings,
        );
        sb.render(true);
        let continuation = sb.last_frame.clone();
        assert!(continuation.contains("g lazygit"), "{continuation}");
        assert!(continuation.contains("t terminal"), "{continuation}");
        sb.key_sequence.clear();

        let removed_file = crate::app_config::parse(
            "[tmux_management]\nenabled=true\n[quick_launchers.nvim]\nenabled=false\n[quick_launchers.lazygit]\nenabled=false\n[quick_launchers.terminal]\nsequence='ot'\nlabel='terminal'\ncommand='fish'\nenabled=false",
        )
        .unwrap();
        sb.settings.settings =
            crate::app_config::resolve(&removed_file, &Default::default()).unwrap();
        sb.normal_keys = sb.settings.settings.normal.clone();
        sb.overlay = Some(Overlay::Help);
        sb.render(true);
        let removed_help = sb.last_frame.clone();
        assert!(!removed_help.contains("nvim"), "{removed_help}");
        assert!(!removed_help.contains("lazygit"), "{removed_help}");
        assert!(!removed_help.contains("terminal"), "{removed_help}");
        assert!(
            !removed_help.contains("optional launchers"),
            "{removed_help}"
        );

        sb.settings.settings =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        sb.normal_keys = sb.settings.settings.normal.clone();
        sb.overlay = Some(Overlay::Help);
        sb.render(true);
        let gated_help = sb.last_frame.clone();
        assert!(!gated_help.contains("nvim"), "{gated_help}");
        assert!(!gated_help.contains("lazygit"), "{gated_help}");
        assert!(!gated_help.contains("terminal"), "{gated_help}");
        assert!(!gated_help.contains("cc"), "{gated_help}");
    }

    fn themed_frames(sb: &mut Sidebar) {
        let tags = format!("v9.9.9\n{}\n", current_tag());
        std::fs::write(sb.plugin_dir.join("target/release/.agenmux-tags"), &tags).unwrap();
        let ansi = regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap();
        let plain = |frame: &str| {
            ansi.replace_all(frame, "")
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let sources = [
            "[theme]\nbase = 'light'",
            "[theme]\nbase = 'terminal'",
            "[theme.colors]\nworking_fg = '#123456'\nworking_bg = 123\nworking_bg_unfocused = 'default'",
            "[theme.colors]\nworking_bg = 123",
            "[theme.colors]\nheader_fg = 17",
            "[theme.colors]\nheader_bg = 123",
            "[theme]\nbase = 'light'\n[theme.colors]\nheader_fg = 17\nheader_bg = 'default'\ntext_fg = '#123456'\nmuted_fg = 99\naccent_fg = 100\nerror_fg = 101\nblocked_fg = 102\nblocked_bg = 103\nblocked_bg_unfocused = 104\nworking_fg = 105\nworking_bg = 106\nworking_bg_unfocused = 107\nidle_fg = 108\nidle_bg = 109\nidle_bg_unfocused = 110\ndone_fg = 111\ndone_bg = 112\ndone_bg_unfocused = 113",
        ];
        for source in sources {
            let file = crate::app_config::parse(source).unwrap();
            let p = Palette::resolve(file.theme.as_ref().unwrap());
            for focused in [false, true] {
                for state in ["blocked", "working", "idle", "done"] {
                    for tick in [0, 2, 7] {
                        sb.rows = vec![row("%1")];
                        sb.rows[0].state = state.into();
                        sb.rows[0].title = "Synthetic task".into();
                        sb.visible = vec![VisiblePane::Agent(0)];
                        sb.sel = 1;
                        sb.active = "%1".into();
                        sb.plugin_selected = focused;
                        sb.tick = tick;
                        for mode in 0..10 {
                            sb.search.query.clear();
                            sb.attention_filter = false;
                            sb.search.editing = false;
                            sb.overlay = None;
                            sb.update = None;
                            match mode {
                                1 => {
                                    sb.search.query = "repo".into();
                                    sb.search.editing = true;
                                }
                                2 => sb.search.query = "repo".into(),
                                3 => {
                                    sb.attention_filter = true;
                                }
                                4 => sb.update = Some("v9.9.9".into()),
                                5 => sb.overlay = Some(Overlay::Help),
                                6 => {
                                    sb.overlay = Some(Overlay::Versions {
                                        sel: 0,
                                        chosen: None,
                                    })
                                }
                                7 => sb.search.query = "absent".into(),
                                8 => sb.rows.clear(),
                                9 => {
                                    sb.overlay = Some(Overlay::Versions {
                                        sel: 0,
                                        chosen: None,
                                    });
                                    std::fs::remove_file(
                                        sb.plugin_dir.join("target/release/.agenmux-tags"),
                                    )
                                    .unwrap();
                                }
                                _ => {}
                            }
                            sb.rebuild_visible(false);
                            sb.palette = Palette::default();
                            sb.render(true);
                            let old_frame = sb.last_frame.clone();
                            let old_text = plain(&old_frame);
                            let old_map = std::fs::read_to_string(&sb.rows_file).unwrap();
                            sb.palette = p.clone();
                            sb.render(true);
                            assert_eq!(
                                plain(&sb.last_frame),
                                old_text,
                                "{source} {state} mode={mode}"
                            );
                            assert_eq!(std::fs::read_to_string(&sb.rows_file).unwrap(), old_map);
                            if mode == 0 {
                                if source == sources[2] && state != "working" {
                                    assert_eq!(
                                        sb.last_frame, old_frame,
                                        "working overrides leave other rows byte-identical"
                                    );
                                }
                                assert!(sb.last_frame.contains(&p.state_bg(state, focused)));
                                assert!(sb.last_frame.contains(
                                    &p.state_fg(state).fg(if focused { "1" } else { "" })
                                ));
                                assert!(sb.last_frame.contains(&p.accent_fg.fg("1")));
                                let restore = format!(
                                    "{E}[0m{}{}",
                                    p.text_fg.fg(""),
                                    p.state_bg(state, focused)
                                );
                                assert!(
                                    sb.last_frame.contains(&restore),
                                    "row restores foreground and fill"
                                );
                            }
                            if [1, 2, 3, 4, 5, 6, 7, 8, 9].contains(&mode) {
                                assert!(sb.last_frame.contains(&p.muted_fg.fg("")));
                            }
                            if mode == 5 || mode == 6 {
                                let overlay_header = if focused || !sb.header_inherited {
                                    p.header_fg.fg("1")
                                } else {
                                    p.header_bg.fg("1")
                                };
                                assert!(sb.last_frame.contains(&overlay_header));
                                if p.header_bg != Palette::default().header_bg {
                                    if focused || !sb.header_inherited {
                                        assert!(sb.last_frame.starts_with(&format!(
                                            "{}{E}[2J{E}[2;2H{}",
                                            p.text_fg.fg(""),
                                            p.header_bg.bg()
                                        )));
                                    } else {
                                        assert!(!sb
                                            .last_frame
                                            .lines()
                                            .next()
                                            .unwrap()
                                            .contains(&p.header_bg.bg()));
                                    }
                                }
                            }
                            if mode == 6 {
                                assert!(sb.last_frame.contains("(current)"));
                            }
                            if mode == 9 {
                                assert!(sb.last_frame.contains(&p.error_fg.fg("2")));
                                std::fs::write(
                                    sb.plugin_dir.join("target/release/.agenmux-tags"),
                                    &tags,
                                )
                                .unwrap();
                            }
                            if mode == 4 && (source == sources[2] || source == sources[3]) {
                                assert_eq!(
                                    sb.last_frame.lines().next(),
                                    old_frame.lines().next(),
                                    "working-only overrides leave update-header bytes unchanged: {source} focused={focused}"
                                );
                            }
                            if mode == 4
                                && (p.header_fg != Palette::default().header_fg
                                    || p.header_bg != Palette::default().header_bg)
                            {
                                let hdr = if focused {
                                    p.header_bg.bg()
                                } else {
                                    String::new()
                                };
                                let fg = if focused || !sb.header_inherited {
                                    p.header_fg.fg("")
                                } else {
                                    p.header_bg.fg("")
                                };
                                assert!(sb
                                    .last_frame
                                    .lines()
                                    .next()
                                    .unwrap()
                                    .contains(&format!("{E}[0m{}{hdr}{fg}", p.text_fg.fg(""))));
                            }
                            // Same engine/output bytes for tty popup and daemon at
                            // matching dimensions. Only the sink and row file differ.
                            {
                                let d = sb.daemon.take().unwrap();
                                let size = term_size();
                                sb.render(true);
                                let popup = sb.last_frame.clone();
                                sb.daemon = Some(d);
                                sb.daemon.as_mut().unwrap().size = size;
                                sb.render(true);
                                assert_eq!(sb.last_frame, popup);
                                sb.daemon.as_mut().unwrap().size = (80, 40);
                            }
                            for size in [(0, 0), (0, 4), (1, 1), (1, 3), (5, 6), (12, 4)] {
                                sb.daemon.as_mut().unwrap().size = size;
                                sb.render(true);
                                let framed = framed_size(size.0, size.1).is_some();
                                let (cols, height) = framed_size(size.0, size.1).unwrap_or(size);
                                let content = if framed_size(size.0, size.1).is_some() {
                                    sb.last_frame.split(&format!("{E}[1;1H")).next().unwrap()
                                } else {
                                    &sb.last_frame
                                };
                                let text = plain(content);
                                let final_column = format!(
                                    "{E}[{}G",
                                    if framed_size(size.0, size.1).is_some() {
                                        cols + 1
                                    } else {
                                        cols
                                    }
                                );
                                assert!(sb
                                    .last_frame
                                    .split(&format!("{E}[1;1H"))
                                    .next()
                                    .unwrap()
                                    .lines()
                                    .zip(text.lines())
                                    .all(|(frame, text)| text.chars().count()
                                        <= cols + usize::from(frame.contains(&final_column))));
                                assert!(
                                    text.lines().count()
                                        <= if framed {
                                            height
                                        } else {
                                            height.saturating_sub(1)
                                        },
                                    "size={size:?} content={text:?}"
                                );
                                assert!(
                                    std::fs::read_to_string(&sb.rows_file)
                                        .unwrap()
                                        .lines()
                                        .count()
                                        <= size.1.saturating_sub(1),
                                    "size={size:?} rows={:?}",
                                    std::fs::read_to_string(&sb.rows_file).unwrap()
                                );
                            }
                            sb.daemon.as_mut().unwrap().size = (80, 40);
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[allow(clippy::option_env_unwrap)]
    fn app_title_identifies_dev_and_release_builds() {
        let expected = if cfg!(debug_assertions) {
            let timestamp = option_env!("AGENMUX_BUILD_TIMESTAMP").expect("debug timestamp");
            assert!(regex::Regex::new(r"^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$")
                .unwrap()
                .is_match(timestamp));
            format!("agenmux dev ({timestamp})")
        } else {
            format!("agenmux v{}", env!("CARGO_PKG_VERSION"))
        };
        assert_eq!(app_title(), expected);
    }

    #[test]
    fn cursor_uses_state_hue_and_focus_bold() {
        assert_eq!(
            cursor_mark(&Palette::default(), true, true, "idle"),
            format!("{E}[1;32m❯{E}[0m ")
        );
        assert_eq!(
            cursor_mark(&Palette::default(), true, false, "idle"),
            format!("{E}[32m❯{E}[0m ")
        );
        assert_eq!(
            cursor_mark(&Palette::default(), true, true, "working"),
            format!("{E}[1;33m❯{E}[0m ")
        );
        assert_eq!(
            cursor_mark(&Palette::default(), false, true, "blocked"),
            "  "
        );
    }

    #[test]
    fn bar_reasserts_the_background_after_every_reset() {
        let line = format!("{E}[1mcodex{E}[0m {E}[2mwork{E}[0m");
        let bg = Palette::default().header_bg.bg();
        let painted = bar(&line, &bg, 14, 10);
        assert!(!painted
            .split(&format!("{E}[0m"))
            .any(|part| { !part.is_empty() && !part.starts_with(&bg) }));
        assert!(painted.ends_with(&format!("    {E}[0m")));
        assert_eq!(bar(&line, "", 14, 10), line);
        assert_eq!(
            Palette::default().state_bg("blocked", true),
            "\x1b[48;2;42;16;16m"
        );
        assert_eq!(
            Palette::default().state_bg("blocked", false),
            "\x1b[48;2;27;10;10m"
        );
    }
}

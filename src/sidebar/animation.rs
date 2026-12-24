//! Animation decisions depend on the rows on screen and a supplied clock.
//! Layout, click maps and deciding whether a patch is safe stay in render.
use super::ui::{cell_width, next_unit};
use super::E;
use crate::app_config::{AppConfig, Palette, ThemeBase};
use std::time::{Duration, Instant};

const STATUS_TICK: Duration = Duration::from_millis(250);
const TEXT_INTERVAL: Duration = Duration::from_micros(66_667);
const ACTIVE_STEPS: u32 = 24;
const CYCLE_STEPS: u32 = 30;
const SHINE_RADIUS: f32 = 6.0;

/// Accumulated across the viewports of all attached readers. A folded
/// branch or a blocked agent can blink without needing text frames.
#[derive(Default, Clone, Copy)]
pub(super) struct Activity {
    indicators: bool,
    shine: bool,
    pulse: bool,
}

impl Activity {
    pub(super) fn observe(&mut self, row: RowAnimation) {
        self.indicators = true;
        self.shine |= matches!(row, RowAnimation::Shine(_));
        self.pulse |= matches!(row, RowAnimation::FinishedPulse(_));
    }

    pub(super) fn animating(self, config: &AppConfig) -> bool {
        self.indicators && config.animate
    }

    pub(super) fn animating_text(self, config: &AppConfig) -> bool {
        (self.shine || self.pulse) && config.text_animations()
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Repaint {
    None,
    Text,
    Status,
}

#[derive(Default)]
pub(super) struct Clock {
    next_tick: Option<Instant>,
    text_started: Option<Instant>,
    tick: u32,
    text_step: u32,
    finished_fade: u8,
}

impl Clock {
    /// Use deadlines so an early input wake never advances or stalls a tick.
    /// A status repaint includes the current text effects.
    pub(super) fn advance(
        &mut self,
        now: Instant,
        visible: Activity,
        config: &AppConfig,
    ) -> (Repaint, Option<Instant>) {
        if !visible.animating(config) {
            self.text_started = None;
            self.text_step = 0;
            self.finished_fade = 0;
            return (Repaint::None, None);
        }
        let next_tick = self.next_tick.get_or_insert(now);
        let status_due = now >= *next_tick;
        if status_due {
            self.tick = (self.tick + 1) % 40; // divisible by 8 (spin) and 4 (blink)
            *next_tick = now + STATUS_TICK;
        }
        let mut deadline = *next_tick;
        let previous = self.text_step;
        let animate_text = visible.animating_text(config);
        if animate_text {
            let started = *self.text_started.get_or_insert(now);
            let elapsed = now.saturating_duration_since(started).as_micros();
            let interval = TEXT_INTERVAL.as_micros();
            let step = (elapsed / interval % u128::from(CYCLE_STEPS)) as u32;
            // A shine rests between passes. The finished pulse continues
            // through that gap, in sync with the blinking indicator.
            let (step, frames) = if step >= ACTIVE_STEPS && !visible.pulse {
                (0, CYCLE_STEPS - step + 1)
            } else {
                (step, 1)
            };
            self.text_step = step;
            let wait = interval * u128::from(frames) - elapsed % interval;
            deadline = deadline.min(now + Duration::from_micros(wait as u64));
            if !visible.pulse {
                self.finished_fade = 0;
            } else if status_due || previous != step {
                self.finished_fade = finished_fade(self.tick, *next_tick - now);
            }
        } else {
            self.text_started = None;
            self.text_step = 0;
            self.finished_fade = 0;
        }
        let repaint = if status_due {
            Repaint::Status
        } else if animate_text && self.text_step != previous {
            Repaint::Text
        } else {
            Repaint::None
        };
        (repaint, Some(deadline))
    }

    /// Two ticks on, two off. A disabled blink stays lit.
    pub(super) fn blink_on(&self, config: &AppConfig) -> bool {
        !config.animate || (self.tick / 2).is_multiple_of(2)
    }

    pub(super) fn dot(&self, config: &AppConfig, palette: &Palette, state: &str) -> String {
        let glyphs = config.glyphs;
        let glyph = match state {
            "blocked" | "done" if !self.blink_on(config) => return " ".into(),
            "working" if config.animate => glyphs.set().spinner[(self.tick % 8) as usize],
            _ => glyphs.state(state),
        };
        let fg = palette.state_fg(state).fg("");
        format!("{fg}{glyph}{E}[0m")
    }

    pub(super) fn effects(
        &self,
        config: &AppConfig,
        palette: &Palette,
        cols: usize,
    ) -> TextEffects {
        let animate = config.text_animations();
        let center = animate
            .then(|| shine_center(self.text_step, cols))
            .flatten();
        let finished_strength = if animate {
            f32::from(self.finished_fade) / f32::from(u8::MAX) * FINISHED_STRENGTH
        } else {
            0.0
        };
        let colors = (center.is_some() || finished_strength > 0.0)
            .then(|| AnimationColors::new(palette, config.theme.base == Some(ThemeBase::Light)));
        TextEffects {
            center,
            finished_strength,
            colors,
        }
    }

    #[cfg(test)]
    pub(super) fn frame(tick: u32, text_step: u32, pulse: bool) -> Self {
        Self {
            tick,
            text_step,
            finished_fade: if pulse {
                finished_fade(tick, STATUS_TICK)
            } else {
                0
            },
            ..Default::default()
        }
    }
}

fn finished_fade(tick: u32, until_next_tick: Duration) -> u8 {
    let elapsed = STATUS_TICK.saturating_sub(until_next_tick).as_secs_f32();
    let phase = (tick % 4) as f32 + elapsed / STATUS_TICK.as_secs_f32();
    let strength = 1.0 - (phase - 2.0).abs() * 0.5;
    let eased = strength * strength * (3.0 - 2.0 * strength);
    (eased * f32::from(u8::MAX)).round() as u8
}

/// A collapsed header shows only the most urgent of its hidden indicators.
pub(super) fn branch_state<'a>(states: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    states
        .filter(|state| matches!(*state, "blocked" | "done" | "working"))
        .max_by_key(|state| match *state {
            "blocked" => 3,
            "done" => 2,
            _ => 1,
        })
}

#[derive(Clone, Copy)]
pub(super) enum RowAnimation {
    Indicator,
    Shine(usize),
    FinishedPulse(usize),
}

impl RowAnimation {
    pub(super) fn for_state(state: &str, from: usize) -> Option<Self> {
        match state {
            "blocked" => Some(Self::Indicator),
            "working" => Some(Self::Shine(from)),
            "done" => Some(Self::FinishedPulse(from)),
            _ => None,
        }
    }

    pub(super) fn apply(self, line: &str, effects: &TextEffects) -> Option<String> {
        let colors = effects.colors.as_ref()?;
        match self {
            Self::Indicator => None,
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

pub(super) struct TextEffects {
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
    (1..=ACTIVE_STEPS).contains(&step).then(|| {
        let progress = (step - 1) as f32 / (ACTIVE_STEPS - 1) as f32;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_config::{Color, Ink};

    fn config() -> AppConfig {
        crate::app_config::resolve(&Default::default(), &Default::default()).unwrap()
    }

    fn activity(state: &str) -> Activity {
        let mut visible = Activity::default();
        if let Some(row) = RowAnimation::for_state(state, 0) {
            visible.observe(row);
        }
        visible
    }

    #[test]
    fn early_input_does_not_advance_the_spinner_or_postpone_blinking() {
        let mut config = config();
        config.animate_text = false;
        let palette = Palette::resolve(&config.theme);
        let now = Instant::now();
        let mut clock = Clock::default();
        let mut visible = activity("working");
        visible.observe(RowAnimation::Indicator);
        for tick in 1..=41 {
            let at = now + STATUS_TICK * (tick - 1);
            let deadline = Some(at + STATUS_TICK);
            assert_eq!(
                clock.advance(at, visible, &config),
                (Repaint::Status, deadline)
            );
            let spinner = config.glyphs.set().spinner[(tick % 8) as usize];
            assert!(clock.dot(&config, &palette, "working").contains(spinner));
            for state in ["blocked", "done"] {
                let off = tick % 4 >= 2;
                assert_eq!(clock.dot(&config, &palette, state) == " ", off);
            }
            assert_eq!(
                clock.advance(at + TEXT_INTERVAL, visible, &config),
                (Repaint::None, deadline)
            );
            assert_eq!(clock.text_step, 0);
            assert_eq!(clock.finished_fade, 0);
        }
    }

    #[test]
    fn a_shine_crosses_the_row_then_sleeps_between_passes() {
        let config = config();
        let start = Instant::now();
        let mut clock = Clock::default();
        let visible = activity("working");
        assert_eq!(
            clock.advance(start, visible, &config),
            (Repaint::Status, Some(start + TEXT_INTERVAL))
        );
        let (repaint, deadline) = clock.advance(start + TEXT_INTERVAL, visible, &config);
        assert_eq!(
            (repaint, deadline),
            (Repaint::Text, Some(start + TEXT_INTERVAL * 2))
        );
        let palette = Palette::resolve(&config.theme);
        assert_eq!(
            clock.effects(&config, &palette, 80).center,
            Some(-SHINE_RADIUS)
        );
        for step in 2..ACTIVE_STEPS {
            clock.advance(start + TEXT_INTERVAL * step, visible, &config);
        }
        assert!(clock.effects(&config, &palette, 80).center.unwrap() > 79.0);
        let resting = start + TEXT_INTERVAL * ACTIVE_STEPS;
        let (repaint, deadline) = clock.advance(resting, visible, &config);
        assert_eq!(repaint, Repaint::Status);
        assert_eq!(deadline, Some(resting + STATUS_TICK));
        assert!(clock.effects(&config, &palette, 80).center.is_none());
        let next_pass = start + TEXT_INTERVAL * (CYCLE_STEPS + 1);
        assert_eq!(
            clock.advance(resting + STATUS_TICK, visible, &config),
            (Repaint::Status, Some(next_pass))
        );
        assert_eq!(clock.advance(next_pass, visible, &config).0, Repaint::Text);
        assert_eq!(clock.text_step, 1);
    }

    #[test]
    fn pulse_follows_the_blink_and_continues_during_the_shine_gap() {
        let config = config();
        let start = Instant::now();
        let mut clock = Clock::default();
        let mut visible = activity("done");
        visible.observe(RowAnimation::Shine(4));
        clock.advance(start, visible, &config);
        assert_eq!(clock.finished_fade, 128);
        assert_eq!(
            clock.advance(start + TEXT_INTERVAL, visible, &config).0,
            Repaint::Text
        );
        assert!((129..255).contains(&clock.finished_fade));
        clock.advance(start + STATUS_TICK, visible, &config);
        assert_eq!(clock.finished_fade, 255);
        assert!(!clock.blink_on(&config));
        clock.advance(start + STATUS_TICK * 2, visible, &config);
        assert_eq!(clock.finished_fade, 128);
        clock.advance(start + STATUS_TICK * 3, visible, &config);
        assert_eq!(clock.finished_fade, 0);
        let gap = start + TEXT_INTERVAL * (ACTIVE_STEPS + 1);
        assert_eq!(
            clock.advance(gap, visible, &config).1,
            Some(gap + TEXT_INTERVAL)
        );
        assert!(clock.finished_fade > 0);
        assert!(clock
            .effects(&config, &Palette::default(), 60)
            .center
            .is_none());
    }

    #[test]
    fn collapsed_headers_keep_only_the_most_urgent_blink() {
        assert_eq!(branch_state(["idle"].into_iter()), None);
        assert_eq!(
            branch_state(["idle", "working"].into_iter()),
            Some("working")
        );
        assert_eq!(branch_state(["done", "working"].into_iter()), Some("done"));
        let hidden = branch_state(["working", "blocked", "done"].into_iter());
        assert_eq!(hidden, Some("blocked"));
        let mut header = Activity::default();
        if hidden.is_some() {
            header.observe(RowAnimation::Indicator);
        }
        let config = config();
        let now = Instant::now();
        let mut clock = Clock::default();
        assert_eq!(
            clock.advance(now, header, &config),
            (Repaint::Status, Some(now + STATUS_TICK))
        );
        assert!(clock.blink_on(&config));
        clock.advance(now + STATUS_TICK, header, &config);
        assert!(!clock.blink_on(&config));
        assert!(!header.animating_text(&config));
    }

    #[test]
    fn idle_and_disabled_views_have_no_deadline_and_restart_text_from_rest() {
        let mut config = config();
        let palette = Palette::resolve(&config.theme);
        let start = Instant::now();
        let mut clock = Clock::default();
        let idle = activity("idle");
        let working = activity("working");
        assert_eq!(clock.advance(start, idle, &config), (Repaint::None, None));
        clock.advance(start, working, &config);
        clock.advance(start + TEXT_INTERVAL * 3, working, &config);
        assert_eq!(clock.text_step, 3);
        assert_eq!(
            clock.advance(start + STATUS_TICK, idle, &config),
            (Repaint::None, None)
        );
        let resume = start + Duration::from_secs(3);
        assert_eq!(
            clock.advance(resume, working, &config),
            (Repaint::Status, Some(resume + TEXT_INTERVAL))
        );
        assert_eq!(clock.text_step, 0);
        config.animate = false;
        assert_eq!(
            clock.advance(resume + STATUS_TICK, working, &config),
            (Repaint::None, None)
        );
        assert!(clock.blink_on(&config));
        assert!(clock
            .dot(&config, &palette, "working")
            .contains(config.glyphs.state("working")));
        assert!(clock.effects(&config, &palette, 80).colors.is_none());
        config.animate = true;
        config.animate_text = false;
        let resume = resume + STATUS_TICK * 2;
        assert_eq!(
            clock.advance(resume, activity("done"), &config),
            (Repaint::Status, Some(resume + STATUS_TICK))
        );
        assert!(clock.effects(&config, &palette, 80).colors.is_none());
    }

    #[test]
    fn effects_keep_the_status_prefix_and_blend_resolved_text_and_muted_roles() {
        let working_prefix = format!("{E}[33m❯{E}[0m {E}[33m⠹{E}[0m ");
        let example = format!("{working_prefix}agent");
        let colors = AnimationColors::new(&Palette::default(), false);
        let highlighted = shine_text(&example, 2.0, 4, &colors);
        assert!(highlighted.starts_with(&working_prefix));
        assert!(highlighted[working_prefix.len()..].contains("[38;2;"));
        let mut custom = Palette {
            text_fg: Ink::Typed(Color::Rgb(80, 100, 120)),
            muted_fg: Ink::Typed(Color::Rgb(100, 120, 140)),
            ..Palette::default()
        };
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
        let fade = |tick| finished_fade(tick, STATUS_TICK);
        assert!(fade(0) < fade(1) && fade(1) < fade(2));
        assert!(fade(2) > fade(3) && fade(3) > fade(4));
    }
}

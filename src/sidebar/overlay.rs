use crate::app_config::{action_for, Action, Document, KeyChord, ValueKind};
use crate::input::{Key, SequenceAction};
use crate::mux::{Ids, Kind};
use crate::release;
use std::path::Path;

use super::render::{back_hint, clip_frame, clip_width, cursor_mark, join, key_hint, nav_label};
use super::ui::{Action as UiAction, Editor, Label, Search, Select, SelectedRow, TextEdit, TopBar};
use super::{MutationTarget, Sidebar, E};

pub(super) enum Overlay {
    Help,
    Versions {
        sel: usize,
        chosen: Option<String>,
    },
    /// Recently closed sessions and windows, newest first. `sel` indexes the
    /// entries that match `search`.
    Undo {
        sel: usize,
        entries: Vec<crate::snapshot::Closed>,
        search: Search,
        forget: Option<String>,
    },
    Settings(Settings),
    Create {
        target: MutationTarget,
        name: TextEdit,
    },
    Rename {
        target: MutationTarget,
        name: TextEdit,
    },
    /// `dd`: one record, or every selected one.
    Confirm(Vec<MutationTarget>),
}

pub(super) struct Settings {
    sel: usize,
    scroll: usize,
    document: Option<Document>,
    edit: Option<SettingEdit>,
    search: Search,
    confirm: bool,
    message: Option<(bool, String)>,
}

impl Settings {
    fn source(&self) -> &str {
        self.document.as_ref().map_or("", |doc| &doc.source)
    }
}

struct SettingEdit {
    name: String,
    kind: ValueKind,
    editor: Editor,
}

struct SettingRow {
    name: String,
    kind: ValueKind,
    persisted: String,
    initial: String,
    effective: String,
    source: String,
}

impl SettingRow {
    fn edit(&self) -> SettingEdit {
        let editor = match self.kind.choices() {
            Some(choices) => Editor::Select(Select::new(&self.initial, choices)),
            None => Editor::TextEdit(TextEdit::new(self.initial.clone())),
        };
        SettingEdit {
            name: self.name.clone(),
            kind: self.kind,
            editor,
        }
    }
}

const SETTINGS_MOUSE_OPTION: usize = 1 << 31;
const MOUSE_SEARCH: usize = u32::MAX as usize;

/// One mouse model for every list: a click selects a row, a double click
/// selects and activates it like Enter, and the search line starts a search.
fn mouse_key(sel: &mut usize, key: Key, total: usize) -> Key {
    match key {
        Key::Select(MOUSE_SEARCH) | Key::Open(MOUSE_SEARCH) => Key::Search,
        Key::Select(index) | Key::Open(index) if index < total => {
            *sel = index;
            if matches!(key, Key::Open(_)) {
                Key::Jump
            } else {
                Key::Other
            }
        }
        Key::Select(_) | Key::Open(_) => Key::Other,
        key => key,
    }
}

/// Row map lines for overlay click targets, in screen order below the title.
fn click_rows(targets: &[Option<usize>]) -> String {
    targets
        .iter()
        .map(|target| match target {
            Some(index) => format!("=\t{index}\t0\n"),
            None => "-\n".into(),
        })
        .collect()
}

fn settings_mouse_key(settings: &mut Settings, key: Key, total: usize) -> Key {
    let (Key::Select(target) | Key::Open(target)) = key else {
        return key;
    };
    if settings.confirm {
        return Key::Other;
    }
    if let Some(SettingEdit {
        editor: Editor::Select(select),
        ..
    }) = &mut settings.edit
    {
        return match target.checked_sub(SETTINGS_MOUSE_OPTION) {
            Some(option) if select.select(option) && matches!(key, Key::Open(_)) => Key::Jump,
            _ => Key::Other,
        };
    }
    if settings.edit.is_some() {
        return Key::Other;
    }
    mouse_key(&mut settings.sel, key, total)
}

impl Overlay {
    /// Text a mutation prompt shows on the cursor row, with whether it is a
    /// Mutation prompts draw inside the list frame; the rest own the screen.
    pub(super) fn renders_inline(&self) -> bool {
        matches!(
            self,
            Overlay::Confirm(_) | Overlay::Create { .. } | Overlay::Rename { .. }
        )
    }

    /// Text a prompt shows on the cursor row when the tree cannot draw it in
    /// place (agent-only mode), with whether it is a destructive confirmation.
    pub(super) fn inline_prompt(&self) -> Option<(String, bool)> {
        Some(match self {
            Overlay::Confirm(targets) if targets.len() > 1 => {
                (format!("delete {} selected? y/N", targets.len()), true)
            }
            Overlay::Confirm(targets) => {
                let kind = match targets.first().map(|target| target.action) {
                    Some(SequenceAction::DeleteSession) => "session",
                    Some(SequenceAction::DeleteWindow) => "window",
                    _ => "pane",
                };
                (format!("delete {kind}? y/N"), true)
            }
            Overlay::Create { target, name } => {
                let kind = match target.action {
                    SequenceAction::CreateSession => "session",
                    _ => "window",
                };
                (format!("new {kind}: {}", name.display("▏")), false)
            }
            Overlay::Rename { target, name } => {
                let kind = match target.action {
                    SequenceAction::RenamePane => "pane",
                    SequenceAction::RenameWindow => "window",
                    _ => "session",
                };
                (format!("{kind} name: {}", name.display("▏")), false)
            }
            Overlay::Help
            | Overlay::Versions { .. }
            | Overlay::Undo { .. }
            | Overlay::Settings(_) => return None,
        })
    }
}

fn picker_tags(plugin_dir: &Path) -> Vec<String> {
    let mut tags = release::cached_tags(plugin_dir);
    tags.truncate(10);
    tags
}

/// The picker's first row toggles auto-update; release rows follow it. Not a
/// tag (no `v`), so it never collides with one.
const AUTO_UPDATE_ROW: &str = "auto-update";

fn picker_sel(tags: &[String], cur: &str, chosen: Option<&str>, sel: usize) -> usize {
    if chosen == Some(AUTO_UPDATE_ROW) {
        return 0;
    }
    let selected = chosen
        .and_then(|tag| tags.iter().position(|t| t == tag))
        .or_else(|| {
            chosen
                .is_none()
                .then(|| tags.iter().position(|t| t == cur))
                .flatten()
        })
        .map_or(sel, |i| i + 1);
    selected.min(tags.len())
}

fn settings_rows(source: &str, effective: &crate::app_config::AppConfig) -> Vec<SettingRow> {
    let persisted_config = crate::app_config::parse(source)
        .and_then(|file| crate::app_config::resolve(&file, &Default::default()))
        .ok();
    let persisted = persisted_config
        .as_ref()
        .map(crate::app_config::rows)
        .unwrap_or_default();
    crate::app_config::rows(effective)
        .into_iter()
        .map(|row| {
            let file = persisted
                .iter()
                .find(|candidate| candidate.name == row.name)
                .filter(|candidate| candidate.source == "file");
            let initial = file.zip(persisted_config.as_ref()).map_or_else(
                || row.initial(effective),
                |(file, config)| file.initial(config),
            );
            SettingRow {
                name: row.name,
                kind: row.kind,
                persisted: file
                    .map(|candidate| candidate.value.clone())
                    .unwrap_or_else(|| "—".into()),
                initial,
                effective: row.value,
                source: row.source,
            }
        })
        .collect()
}

fn visible_settings_rows(
    settings: &Settings,
    effective: &crate::app_config::AppConfig,
) -> Vec<SettingRow> {
    settings_rows(settings.source(), effective)
        .into_iter()
        .filter(|row| {
            settings.search.matches(&row.name) || settings.search.matches(setting_label(&row.name))
        })
        .collect()
}

fn setting_group(name: &str) -> &'static str {
    if name.starts_with("display.") {
        "Display"
    } else if name.starts_with("behavior.") {
        "Behavior"
    } else if name.starts_with("tmux_management.") {
        "Tmux management"
    } else if name.starts_with("quick_launchers.") {
        "Quick launchers"
    } else if name == "theme.base" {
        "Theme"
    } else if name.starts_with("theme.colors.") {
        "Colors"
    } else {
        "Keymap"
    }
}

fn setting_label(name: &str) -> &str {
    name.strip_prefix("keys.")
        .or_else(|| name.strip_prefix("quick_launchers."))
        .unwrap_or_else(|| name.rsplit('.').next().unwrap_or(name))
}

/// Booleans flip in place instead of opening an editor.
fn toggled_value(row: &SettingRow) -> Option<&'static str> {
    (row.kind == ValueKind::Bool).then_some(if row.initial == "true" {
        "false"
    } else {
        "true"
    })
}

fn select_move(
    key: &Key,
    normal: &std::collections::BTreeMap<Action, Vec<KeyChord>>,
) -> Option<isize> {
    match key {
        Key::Up | Key::WheelUp => Some(-1),
        Key::Down | Key::WheelDown => Some(1),
        Key::Text(text) => match action_for(normal, KeyChord::parse(text).ok()?) {
            Some(Action::Up) => Some(-1),
            Some(Action::Down) => Some(1),
            _ => None,
        },
        _ => None,
    }
}

fn settings_state(document: Result<Document, crate::app_config::ConfigError>) -> Settings {
    let (document, message) = match document {
        Ok(document) => (Some(document), None),
        Err(error) => (None, Some((true, error.to_string()))),
    };
    Settings {
        sel: 0,
        scroll: 0,
        document,
        edit: None,
        search: Search::default(),
        confirm: false,
        message,
    }
}

fn render_settings(
    settings: &mut Settings,
    effective: &crate::app_config::AppConfig,
    palette: &crate::app_config::Palette,
    focused: bool,
    header: &str,
    cols: usize,
    rows: usize,
) -> (String, Vec<Option<usize>>) {
    let all = visible_settings_rows(settings, effective);
    let hint = |action, what| key_hint(&effective.normal, action, what);
    let back = back_hint(&effective.normal, "back");
    let cancel = back_hint(&effective.normal, "cancel");
    let show_revert = settings.search.query.is_empty();
    let total = all.len() + usize::from(show_revert);
    settings.sel = if total == 0 {
        0
    } else {
        settings.sel.min(total - 1)
    };
    let selected = all.get(settings.sel);
    let mut out = format!("{header}\n");
    let mut targets = Vec::new();
    if settings.confirm {
        out.push_str(&format!("\nRevert to defaults?\n\nPersisted customizations will be removed.\nCLI and tmux overrides remain effective.\n\n{}", join(&[hint(Action::Jump, "confirm"), cancel])));
        return (clip_frame(&out, cols, rows.saturating_sub(1)), targets);
    }
    if settings.document.is_none() {
        if let Some((_, message)) = &settings.message {
            out.push_str(&format!("\nerror: {message}\n\n{back}"));
        }
        return (clip_frame(&out, cols, rows.saturating_sub(1)), targets);
    }
    if let Some(SettingEdit {
        name,
        editor: Editor::TextEdit(edit),
        ..
    }) = &settings.edit
    {
        out.push_str(&format!(
            "\n{name}\n\n> {}\n\nEnter apply · Esc cancel",
            edit.display_clipped("_", cols.saturating_sub(2))
        ));
        if let Some((error, message)) = &settings.message {
            out.push_str(&format!(
                "\n\n{}{}{}",
                if *error { "error: " } else { "" },
                message,
                E
            ));
        }
        return (clip_frame(&out, cols, rows.saturating_sub(1)), targets);
    }
    let select = settings.edit.as_ref().and_then(|edit| match &edit.editor {
        Editor::Select(select) => Some(select),
        Editor::TextEdit(_) => None,
    });
    out.push_str(&format!(
        "\n{}\n",
        settings.search.line(cols, &hint(Action::Search, "search"))
    ));
    targets.extend([None, Some(MOUSE_SEARCH)]);
    let narrow = cols < 80;
    if !narrow {
        out.push_str("  setting                    persisted      effective      source\n");
        targets.push(None);
    }
    // Reserve chrome, category headers, and expanded options before computing
    // selectable rows so short panes keep the active control visible.
    let groups = all
        .iter()
        .map(|row| setting_group(&row.name))
        .fold(Vec::<&str>::new(), |mut groups, group| {
            if groups.last().copied() != Some(group) {
                groups.push(group);
            }
            groups
        })
        .len();
    let fixed_rows = if narrow { 8 } else { 6 };
    let height = rows
        .saturating_sub(fixed_rows + groups + select.map_or(0, Select::height))
        .max(1);
    if settings.sel < settings.scroll {
        settings.scroll = settings.sel;
    } else if settings.sel >= settings.scroll + height {
        settings.scroll = settings.sel + 1 - height;
    }
    let end = (settings.scroll + height).min(total);
    let mut last_group = settings
        .scroll
        .checked_sub(1)
        .and_then(|index| all.get(index))
        .map(|row| setting_group(&row.name))
        .unwrap_or("");
    for index in settings.scroll..end {
        if index == all.len() {
            let line = UiAction::new("Revert to defaults").render(index == settings.sel);
            out.push_str(
                &SelectedRow::new(palette, index == settings.sel, focused).render(&line, cols),
            );
            out.push('\n');
            targets.push(Some(index));
            continue;
        }
        let row = &all[index];
        let group = setting_group(&row.name);
        let first = group != last_group;
        last_group = group;
        let mark = if index == settings.sel { "❯" } else { " " };
        if first {
            out.push_str(&format!("  {E}[7m {group} {E}[0m\n"));
            targets.push(None);
        }
        let name = setting_label(&row.name);
        let line = if narrow {
            Label::new(name).render(mark, &row.effective)
        } else {
            format!(
                "{mark} {:<26} {:<14} {:<14} {}",
                name, row.persisted, row.effective, row.source
            )
        };
        out.push_str(
            &SelectedRow::new(palette, index == settings.sel, focused).render(&line, cols),
        );
        out.push('\n');
        targets.push(Some(index));
        if index == settings.sel {
            if let Some(select) = select {
                for (option_index, option) in select.render().enumerate() {
                    out.push_str(&option);
                    out.push('\n');
                    targets.push(Some(SETTINGS_MOUSE_OPTION + option_index));
                }
            }
        }
    }
    if all.is_empty() && !show_revert {
        out.push_str("  No settings match\n");
        targets.push(None);
    }
    if narrow {
        if let Some(row) = selected {
            out.push_str(&format!(
                "\n{}\npersisted: {} · effective: {} ({})\n",
                row.name, row.persisted, row.effective, row.source
            ));
            targets.extend([None, None, None]);
        }
    }
    if let Some((error, message)) = &settings.message {
        out.push_str(&format!(
            "\n{}{}",
            if *error { "error: " } else { "" },
            message
        ));
    } else if select.is_some() {
        out.push_str(if narrow {
            "\njk choose · Enter save · Esc cancel"
        } else {
            "\n↑↓/jk choose · Enter save · Esc cancel"
        });
    } else if settings.search.editing {
        out.push_str(&format!("\n{}", Search::EDIT_HINT));
    } else {
        let (search, leave) = if settings.search.active() {
            ("refine", back_hint(&effective.normal, "clear"))
        } else {
            (if narrow { "find" } else { "search" }, back)
        };
        let nav = nav_label(&effective.normal, true, false);
        let nav = if nav.is_empty() {
            nav
        } else {
            format!("{nav} move")
        };
        out.push_str(&format!(
            "\n{}",
            join(&[
                nav,
                hint(Action::Jump, "edit"),
                hint(Action::Search, search),
                leave,
            ])
        ));
    }
    targets.extend([None, None]);
    let frame = clip_frame(&out, cols, rows.saturating_sub(1));
    targets.truncate(frame.lines().count().saturating_sub(1));
    (frame, targets)
}

impl Sidebar {
    /// Version picker: update or roll back to any release the last check saw.
    /// Selecting one switches the source, the engine, and restarts the view.
    pub(super) fn versions(&mut self) {
        // opening the picker is an explicit "what is out there?" — ask now
        // instead of serving a list that the daily check may have left a day
        // old. It lands in the file and normal scan renders pick it up live.
        let plugin_dir = self.plugin_dir.clone();
        let note = self.update_note.clone();
        std::thread::spawn(move || {
            let line = crate::autoupdate::picker_note(&plugin_dir);
            *note.lock().unwrap_or_else(|e| e.into_inner()) = line;
            release::refresh(&plugin_dir);
        });
        self.overlay = Some(Overlay::Versions {
            sel: 0,
            chosen: None,
        });
        self.last_frame.clear();
    }

    /// Flip `behavior.auto_update` through the settings writer, so turning it
    /// on clears a failed target exactly as the settings view does.
    fn toggle_auto_update(&mut self) {
        let value = if self.settings.settings.auto_update {
            "false"
        } else {
            "true"
        };
        let result = crate::app_config::document()
            .map_err(|error| error.to_string())
            .and_then(|mut document| {
                let next = crate::app_config::edit_document(
                    &document.source,
                    "behavior.auto_update",
                    Some(value),
                )
                .map_err(|error| error.to_string())?;
                self.apply_settings_source(&mut document, next)
            });
        let line = match result {
            Ok(()) => crate::autoupdate::picker_note(&self.plugin_dir),
            Err(error) => Some(format!("auto-update not changed: {error}")),
        };
        *self.update_note.lock().unwrap_or_else(|e| e.into_inner()) = line;
        self.reclaim_key_table();
    }

    pub(super) fn render_overlay(
        &mut self,
        (cols, rows): (usize, usize),
        primary: bool,
    ) -> (String, String) {
        let top_bar = TopBar::new(
            &self.palette,
            self.list.plugin_selected,
            self.header_inherited,
        );
        let header = |name| top_bar.overlay(name, cols);
        let muted = self.palette.muted_fg.fg("");
        let error = self.palette.error_fg.fg("2");
        let mut click_rows = String::new();
        let text = match &mut self.overlay {
            Some(Overlay::Help) => {
                let accept = self.search_keys[&Action::Accept]
                    .first()
                    .map_or(String::new(), |c| {
                        format!(
                            "; {} enables {}",
                            c.label(false),
                            self.nav_label(false, false)
                        )
                    });
                let mut keys = vec![(self.nav_label(false, true), "move selection".to_string())];
                let jump = if self.settings.settings.show_all_panes {
                    "jump to pane"
                } else {
                    "jump to agent"
                };
                for (action, what) in [
                    (Action::Jump, jump.to_string()),
                    (Action::Search, format!("live search{accept}")),
                    (Action::Filter, "toggle user attention filter".into()),
                    (Action::Reset, "clear filters / show all".into()),
                    (Action::Versions, "update / switch version".into()),
                    (Action::Settings, "application settings".into()),
                    (Action::Close, "close sidebar".into()),
                    (Action::Help, "this help".into()),
                ] {
                    keys.push((self.labels(&self.normal_keys, action, false), what));
                }
                if action_for(&self.normal_keys, KeyChord::Printable(b'.')).is_none() {
                    keys.push((".".into(), "show all panes / agents".into()));
                }
                let bindings = crate::input::sequence_bindings(&self.settings.settings);
                if bindings
                    .iter()
                    .any(|binding| binding.sequence.len() == 2 && binding.sequence.starts_with('o'))
                {
                    keys.push(("o".into(), "optional launchers".into()));
                }
                for binding in bindings {
                    let prefix = binding.sequence.as_bytes()[0];
                    if action_for(&self.normal_keys, KeyChord::Printable(prefix)).is_none() {
                        keys.push((binding.sequence, binding.label));
                    }
                }
                // Fixed all-pane tree keys, listed while no action claims them.
                let (fold, open) = match crate::app_config::fold_key(&self.normal_keys) {
                    b'l' => ('l', 'h'),
                    _ => ('h', 'l'),
                };
                for (label, chord, what) in [
                    (
                        "Space",
                        KeyChord::Printable(b' '),
                        format!("fold branch ({fold}/← fold, {open}/→ open)"),
                    ),
                    (
                        "z/Z",
                        KeyChord::Printable(b'z'),
                        "fold / open all branches".into(),
                    ),
                    (
                        "u",
                        KeyChord::Printable(b'u'),
                        "recently closed (undo)".into(),
                    ),
                    (
                        "v/V",
                        KeyChord::Printable(b'v'),
                        "select / select a range".into(),
                    ),
                ] {
                    if action_for(&self.normal_keys, chord).is_none() {
                        keys.push((label.into(), what));
                    }
                }
                let keys: String = keys
                    .iter()
                    .filter(|(label, _)| !label.is_empty())
                    .map(|(label, what)| format!("{label:<8} {what}\n"))
                    .collect();
                let (spins, blinks) = if self.settings.settings.animate {
                    (" (spinner)", " (blinks)")
                } else {
                    ("", "")
                };
                // Show a steady example of each indicator, including during a blink.
                let legend = super::animation::Clock::default();
                let dot = |state| legend.dot(&self.settings.settings, &self.palette, state);
                format!(
                    "{}\n\n\
{E}[1mstatus{E}[0m\n\
 {}  idle\n\
 {}  working{spins}\n\
 {}  blocked, waiting for input{blinks}\n\
 {}  done, not viewed yet{blinks}\n\n\
{E}[1mkeys{E}[0m\n{keys}\n\
{muted}press any key to return{E}[0m",
                    header("help"),
                    dot("idle"),
                    dot("working"),
                    dot("blocked"),
                    dot("done"),
                )
            }
            Some(Overlay::Versions { sel, chosen }) => {
                let cur = release::CURRENT_TAG;
                let tags = picker_tags(&self.plugin_dir);
                let ready = crate::autoupdate::ready_target(&self.plugin_dir);
                let note = self
                    .update_note
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                *sel = picker_sel(&tags, cur, chosen.as_deref(), *sel);
                let mut text = format!("{}\n\n", header("versions"));
                let mut targets = vec![None, Some(0), None];
                targets.extend((1..=tags.len()).map(Some));
                click_rows = self::click_rows(&targets);
                let mark = cursor_mark(&self.palette, *sel == 0, true, "idle");
                let state = if self.settings.settings.auto_update {
                    "on"
                } else {
                    "off"
                };
                text.push_str(&format!("{mark}{AUTO_UPDATE_ROW} {muted}{state}{E}[0m\n\n"));
                if tags.is_empty() {
                    text.push_str(&format!(
                        " {error}no releases found — checking…{E}[0m\n\n\
                         {muted}{}{E}[0m",
                        self.back_hint()
                    ));
                } else {
                    for (i, t) in tags.iter().enumerate() {
                        let mark = cursor_mark(&self.palette, i + 1 == *sel, true, "idle");
                        let tail = if *t == cur {
                            format!(" {muted}(current){E}[0m")
                        } else if ready.as_deref() == Some(t.as_str()) {
                            format!(" {muted}(ready · next start){E}[0m")
                        } else {
                            String::new()
                        };
                        text.push_str(&format!("{mark}{t}{tail}\n"));
                    }
                    let hint = join(&[
                        self.hint(&self.normal_keys, Action::Jump, "switch"),
                        self.nav_label(true, true),
                        self.back_hint(),
                    ]);
                    if let Some(note) = note {
                        text.push_str(&format!("\n {muted}{note}{E}[0m\n"));
                    }
                    text.push_str(&format!("\n{muted}{hint}{E}[0m"));
                }
                text
            }
            Some(Overlay::Undo {
                sel,
                entries,
                search,
                forget,
            }) => {
                let (sel, any, active, editing) =
                    (*sel, !entries.is_empty(), search.active(), search.editing);
                let shown: Vec<_> = undo_matches(entries, search)
                    .into_iter()
                    .map(|index| entries[index].clone())
                    .collect();
                // A pending forget takes the blank row under the title, which
                // stays on screen however long the list grows.
                let prompt = forget
                    .as_ref()
                    .and_then(|id| entries.iter().find(|entry| entry.id == *id))
                    .map_or(String::new(), |entry| {
                        let kind = undo_kind(entry);
                        // "forget <kind> " and "? y/N" frame the clipped label.
                        let room = cols.saturating_sub(kind.len() + 13);
                        let label = clip_width(&undo_label(entry), room);
                        format!("{error}forget {kind} {}? y/N{E}[0m", label.trim_end())
                    });
                let mut text = format!("{}\n{prompt}\n", header("recently closed"));
                let mut targets = vec![None];
                if active {
                    // Drawn only while active, when the row shows the query.
                    text.push_str(&format!("{}\n\n", search.line(cols, "")));
                    targets.extend([Some(MOUSE_SEARCH), None]);
                }
                // Dims from the last scan; restore re-checks tmux.
                let mut live = crate::snapshot::Live::default();
                for pane in &self.list.panes {
                    live.windows
                        .insert((pane.session_name.clone(), pane.window_index));
                    live.ids.insert(pane.window_id.clone());
                }
                let width = shown.iter().map(|e| undo_label(e).chars().count()).max();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let mut last_day = None;
                for (i, entry) in shown.iter().enumerate() {
                    let (day, time) = clock(entry.time, now);
                    if last_day.as_ref() != Some(&day) {
                        if last_day.is_some() {
                            text.push('\n');
                            targets.push(None);
                        }
                        let accent = self.palette.accent_fg.fg("1");
                        text.push_str(&format!("  {accent}{day}{E}[0m\n"));
                        targets.push(None);
                        last_day = Some(day);
                    }
                    targets.push(Some(i));
                    let mark = cursor_mark(&self.palette, i == sel, true, "idle");
                    let (dim, end) = if entry.blocked(&live) {
                        (muted.as_str(), format!("{E}[0m"))
                    } else {
                        ("", String::new())
                    };
                    text.push_str(&format!(
                        "{mark}{dim}{time}  {:<7}  {:<w$}  {}{end}\n",
                        undo_kind(entry),
                        undo_label(entry),
                        undo_summary(entry),
                        w = width.unwrap_or(0),
                    ));
                }
                if shown.is_empty() {
                    let empty = if any {
                        "no entries match"
                    } else if self.settings.settings.tmux_management_undo_history == 0 {
                        "off: tmux_management.undo_history = 0"
                    } else {
                        "nothing closed yet"
                    };
                    text.push_str(&format!(" {muted}{empty}{E}[0m\n"));
                }
                let (find, back) = if active {
                    (
                        key_hint(&self.normal_keys, Action::Search, "refine"),
                        back_hint(&self.normal_keys, "clear"),
                    )
                } else {
                    (
                        key_hint(&self.normal_keys, Action::Search, "search"),
                        back_hint(&self.normal_keys, "back"),
                    )
                };
                let hint = if forget.is_some() {
                    String::new()
                } else if editing {
                    Search::EDIT_HINT.into()
                } else if self.settings.settings.tmux_management_enabled {
                    join(&[
                        self.hint(&self.normal_keys, Action::Jump, "restore"),
                        if self.forget_available() {
                            "d forget".into()
                        } else {
                            String::new()
                        },
                        find,
                        back,
                    ])
                } else {
                    join(&["restore needs tmux management".into(), find, back])
                };
                text.push_str(&format!("\n{muted}{hint}{E}[0m"));
                click_rows = self::click_rows(&targets);
                text
            }
            Some(Overlay::Settings(settings)) => {
                let scroll = settings.scroll;
                let (text, targets) = render_settings(
                    settings,
                    &self.settings.settings,
                    &self.palette,
                    self.list.plugin_selected,
                    &header("settings"),
                    cols,
                    rows,
                );
                if !primary {
                    settings.scroll = scroll;
                }
                click_rows = self::click_rows(&targets);
                text
            }
            // Mutation prompts render inline in the list frame.
            Some(Overlay::Create { .. } | Overlay::Rename { .. } | Overlay::Confirm(_)) | None => {
                return (String::new(), String::new());
            }
        };
        (text, click_rows)
    }

    pub(super) fn open_rename_input(&mut self, mut target: MutationTarget, action: SequenceAction) {
        target.action = action;
        let kind = match action {
            SequenceAction::RenamePane => Kind::Pane,
            SequenceAction::RenameWindow => Kind::Window,
            SequenceAction::RenameSession => Kind::Session,
            _ => return,
        };
        let ids = Ids {
            session: &target.session_id,
            window: &target.window_id,
            pane: &target.pane_id,
        };
        match self.mux.name(kind, ids) {
            Ok(name) => {
                let name = name
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect();
                self.overlay = Some(Overlay::Rename {
                    target,
                    name: TextEdit::with_limit(name, 128),
                });
            }
            Err(error) => {
                self.restore_mutation_input(&target.client);
                self.mutation_error(&target.client, &error.to_string());
            }
        }
    }

    pub(super) fn overlay_key(&mut self, key: Key) -> super::DispatchResult {
        if matches!(self.overlay, Some(Overlay::Settings(_))) {
            self.settings_key(key);
            return super::DispatchResult::Continue;
        }
        let Some(overlay) = self.overlay.take() else {
            return super::DispatchResult::Continue;
        };
        match overlay {
            Overlay::Settings(_) => unreachable!("settings keys are routed above"),
            Overlay::Help => self.close_overlay(),
            Overlay::Versions {
                mut sel,
                mut chosen,
            } => {
                let tags = picker_tags(&self.plugin_dir);
                let cur = release::CURRENT_TAG;
                sel = picker_sel(&tags, cur, chosen.as_deref(), sel);
                match mouse_key(&mut sel, key, tags.len() + 1) {
                    Key::Down => sel = (sel + 1).min(tags.len()),
                    Key::Up => sel = sel.saturating_sub(1),
                    Key::Jump if sel == 0 => self.toggle_auto_update(),
                    Key::Jump => {
                        if let Some(tag) = tags.get(sel - 1).filter(|tag| **tag != cur) {
                            self.switch_version(tag);
                            // A popup's toggle holds the installation lease
                            // until the popup closes; close it for the switch.
                            if self.daemon.is_none() {
                                if let Some(pin) = &self.pin {
                                    let _ = std::fs::remove_file(pin);
                                }
                                return super::DispatchResult::Break;
                            }
                        }
                        self.close_overlay();
                        return super::DispatchResult::Continue;
                    }
                    Key::AllStates | Key::Quit | Key::Close => {
                        self.close_overlay();
                        return super::DispatchResult::Continue;
                    }
                    _ => {}
                }
                chosen = match sel {
                    0 => Some(AUTO_UPDATE_ROW.into()),
                    _ => tags.get(sel - 1).cloned(),
                };
                self.overlay = Some(Overlay::Versions { sel, chosen });
            }
            Overlay::Undo {
                mut sel,
                mut entries,
                mut search,
                mut forget,
            } => {
                if let Some(id) = forget.take() {
                    if self.forget_available() && matches!(&key, Key::Text(text) if text == "y") {
                        if let Some(index) = entries.iter().position(|entry| entry.id == id) {
                            let entry = entries.remove(index);
                            if let Some(store) = self.snapshot.as_mut() {
                                store.forget(&entry.id);
                            }
                            sel = sel.min(undo_matches(&entries, &search).len().saturating_sub(1));
                        }
                    }
                    self.overlay = Some(Overlay::Undo {
                        sel,
                        entries,
                        search,
                        forget,
                    });
                    self.sync_key_table();
                    self.last_frame.clear();
                    return super::DispatchResult::Continue;
                }
                let shown = undo_matches(&entries, &search);
                let key = mouse_key(&mut sel, key, shown.len());
                let picked = shown.get(sel).copied();
                if let Some(reset) = search.key(&key, self.search_start(&key)) {
                    if reset {
                        sel = 0;
                    }
                    self.overlay = Some(Overlay::Undo {
                        sel,
                        entries,
                        search,
                        forget,
                    });
                    // `/` and Esc leave the sidebar table; typing needs the edit one.
                    self.sync_key_table();
                    self.last_frame.clear();
                    return super::DispatchResult::Continue;
                }
                match key {
                    Key::Down => sel = (sel + 1).min(shown.len().saturating_sub(1)),
                    Key::Up => sel = sel.saturating_sub(1),
                    // A blocked entry keeps the list open; Enter's binding has
                    // left the sidebar key table, so take it back.
                    Key::Jump
                        if picked.is_some_and(|index| !self.restore_closed(&entries[index])) =>
                    {
                        self.reclaim_key_table()
                    }
                    Key::Jump => {
                        self.close_overlay();
                        return super::DispatchResult::Continue;
                    }
                    // `d` reaches the sidebar as the `dd` sequence prefix, which
                    // exists only with tmux management on.
                    Key::Sequence('d', _) if self.forget_available() => {
                        forget = picked.map(|index| entries[index].id.clone());
                        if forget.is_some() {
                            self.use_key_table(crate::mux::InputMode::Settings);
                        }
                    }
                    Key::AllStates | Key::Quit | Key::Close => {
                        self.close_overlay();
                        return super::DispatchResult::Continue;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::Undo {
                    sel,
                    entries,
                    search,
                    forget,
                });
            }
            Overlay::Create { target, mut name } => {
                if name.handle(&key) {
                    self.overlay = Some(Overlay::Create { target, name });
                } else {
                    match key {
                        Key::Jump => return self.execute_mutation(&target, name.value()),
                        Key::AllStates | Key::Quit | Key::Close => {
                            self.restore_mutation_input(&target.client)
                        }
                        _ => self.overlay = Some(Overlay::Create { target, name }),
                    }
                }
            }
            Overlay::Rename { target, mut name } => {
                if name.handle(&key) {
                    self.overlay = Some(Overlay::Rename { target, name });
                } else {
                    match key {
                        Key::Jump if name.trim().is_empty() => {
                            self.restore_mutation_input(&target.client)
                        }
                        Key::Jump => return self.execute_mutation(&target, name.value()),
                        Key::AllStates | Key::Quit | Key::Close => {
                            self.restore_mutation_input(&target.client)
                        }
                        _ => self.overlay = Some(Overlay::Rename { target, name }),
                    }
                }
            }
            Overlay::Confirm(targets) => {
                let confirmed = matches!(key, Key::Text(ref text) if text == "y");
                if confirmed {
                    return self.execute_deletes(&targets);
                }
                if let Some(target) = targets.first() {
                    self.restore_mutation_input(&target.client);
                }
            }
        }
        self.follow_selection = true;
        self.last_frame.clear();
        super::DispatchResult::Continue
    }

    fn close_overlay(&mut self) {
        self.overlay = None;
        if self.daemon.is_none() {
            print!("{E}[2J");
        }
        self.last_frame.clear();
        self.reclaim_key_table();
    }

    fn reclaim_key_table(&mut self) {
        self.use_key_table(crate::mux::InputMode::Normal);
    }

    /// nohup + no wait: update kills the panes this engine renders into, and a
    /// pane kill would otherwise SIGHUP the switch halfway through. Its own
    /// process group: closing a Rex block ends the block's whole group.
    fn switch_version(&mut self, tag: &str) {
        use std::os::unix::process::CommandExt;
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let _ = std::process::Command::new("nohup")
            .process_group(0)
            .arg(exe)
            .arg("update")
            .arg(tag)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    /// Forgetting rides the `dd` prefix: management on and `d` unbound.
    fn forget_available(&self) -> bool {
        self.settings.settings.tmux_management_enabled
            && action_for(&self.normal_keys, KeyChord::Printable(b'd')).is_none()
    }

    /// An overlay text field has focus: keys arrive as text, not commands.
    pub(super) fn overlay_editing(&self) -> bool {
        match &self.overlay {
            Some(Overlay::Settings(settings)) => settings.edit.is_some() || settings.search.editing,
            Some(Overlay::Undo { search, forget, .. }) => search.editing || forget.is_some(),
            _ => false,
        }
    }

    /// Text fields read from the edit table; everything else from the
    /// sidebar's own.
    fn sync_key_table(&mut self) {
        if self.overlay_editing() {
            self.use_key_table(crate::mux::InputMode::Settings);
        } else {
            self.reclaim_key_table();
        }
    }

    /// The configured search key, as a command or as typed text.
    fn search_start(&self, key: &Key) -> bool {
        matches!(key, Key::Search)
            || matches!(
                key,
                Key::Text(text)
                    if KeyChord::parse(text)
                        .ok()
                        .and_then(|chord| action_for(&self.settings.settings.normal, chord))
                        == Some(Action::Search)
            )
    }

    fn use_key_table(&mut self, mode: crate::mux::InputMode) {
        if self.daemon.is_some() {
            self.mux.input_mode(None, mode);
        }
    }

    fn apply_settings_source(
        &mut self,
        document: &mut Document,
        source: String,
    ) -> Result<(), String> {
        let position = self.settings.settings.sidebar_position;
        let refreshed = document.apply(
            source,
            &mut self.settings,
            self.mux.as_mut(),
            &self.plugin_dir,
        )?;
        let position_changed = position != self.settings.settings.sidebar_position;
        // Popups leave this to the daemon, which sees the reload.
        // This overlay reinstalled the keys, so docking only moves the panes.
        if position_changed && self.daemon.is_some() {
            self.mux.dock(&self.plugin_dir, &self.settings.settings);
        }
        if refreshed.width_changed && self.daemon.is_some() {
            let wopt = self.settings.settings.sidebar_width as usize;
            for m in self.mux.sidebar_panes().unwrap_or_default() {
                let width = m.win_size.0.saturating_sub(2).max(1).min(wopt);
                self.mux.resize_panes(&[(m.pane, width)]);
            }
        }
        self.adopt_reload(refreshed);
        Ok(())
    }

    fn settings_key(&mut self, key: Key) {
        let read_only = matches!(
            &self.overlay,
            Some(Overlay::Settings(Settings { document: None, .. }))
        );
        if read_only {
            if matches!(key, Key::AllStates | Key::Quit | Key::Close) {
                self.close_overlay();
            }
            self.last_frame.clear();
            return;
        }
        let (rows, show_revert) = match &self.overlay {
            Some(Overlay::Settings(settings)) => (
                visible_settings_rows(settings, &self.settings.settings),
                settings.search.query.is_empty(),
            ),
            _ => return,
        };
        let key = match &mut self.overlay {
            Some(Overlay::Settings(settings)) => {
                settings_mouse_key(settings, key, rows.len() + usize::from(show_revert))
            }
            _ => return,
        };
        let search_start = self.search_start(&key);
        let select_delta = select_move(&key, &self.settings.settings.normal);
        let mut candidate = None;
        let mut close = false;
        if let Some(Overlay::Settings(settings)) = &mut self.overlay {
            let Some(document) = &settings.document else {
                return;
            };
            settings.message = None;
            if settings.confirm {
                match key {
                    Key::Jump => match crate::app_config::revert_document(&document.source) {
                        Ok(source) => candidate = Some(source),
                        Err(error) => settings.message = Some((true, error.to_string())),
                    },
                    Key::AllStates | Key::Quit | Key::Close => settings.confirm = false,
                    _ => {}
                }
            } else if let Some(edit) = &mut settings.edit {
                if let Editor::TextEdit(editor) = &mut edit.editor {
                    if editor.handle(&key) {
                        self.last_frame.clear();
                        return;
                    }
                }
                match key {
                    Key::Backspace | Key::ClearSearch | Key::Delete | Key::Home | Key::End => {}
                    Key::Text(_) | Key::Up | Key::Down | Key::Left | Key::Right => {
                        if let Editor::Select(select) = &mut edit.editor {
                            let delta = match key {
                                Key::Left => Some(-1),
                                Key::Right => Some(1),
                                _ => select_delta,
                            };
                            if let Some(delta) = delta {
                                select.move_by(delta);
                            }
                        }
                    }
                    Key::Jump => {
                        match edit.kind.toml(edit.editor.value()).and_then(|value| {
                            crate::app_config::edit_document(
                                &document.source,
                                &edit.name,
                                Some(&value),
                            )
                            .map_err(|error| error.to_string())
                        }) {
                            Ok(source) => candidate = Some(source),
                            Err(error) => settings.message = Some((true, error)),
                        }
                    }
                    Key::AllStates | Key::Quit | Key::Close => settings.edit = None,
                    _ => {}
                }
            } else if let Some(reset) = settings.search.key(&key, search_start) {
                if reset {
                    settings.sel = 0;
                    settings.scroll = 0;
                }
            } else {
                match key {
                    _ if select_delta == Some(1) && !rows.is_empty() => {
                        let last = rows.len() + usize::from(show_revert) - 1;
                        settings.sel = (settings.sel + 1).min(last);
                    }
                    _ if select_delta == Some(-1) => {
                        settings.sel = settings.sel.saturating_sub(1);
                    }
                    Key::Jump if show_revert && settings.sel == rows.len() => {
                        settings.confirm = true
                    }
                    Key::Jump => {
                        if let Some(row) = rows.get(settings.sel) {
                            if let Some(value) = toggled_value(row) {
                                match crate::app_config::edit_document(
                                    &document.source,
                                    &row.name,
                                    Some(value),
                                ) {
                                    Ok(source) => candidate = Some(source),
                                    Err(error) => {
                                        settings.message = Some((true, error.to_string()))
                                    }
                                }
                            } else {
                                settings.edit = Some(row.edit());
                            }
                        }
                    }
                    Key::AllStates | Key::Quit | Key::Close => close = true,
                    _ => {}
                }
            }
        }
        if let Some(source) = candidate {
            let Some(Overlay::Settings(settings)) = &mut self.overlay else {
                return;
            };
            let Some(mut document) = settings.document.take() else {
                return;
            };
            let result = self.apply_settings_source(&mut document, source);
            if let Some(Overlay::Settings(settings)) = &mut self.overlay {
                settings.document = Some(document);
                match result {
                    Ok(()) => {
                        settings.edit = None;
                        settings.confirm = false;
                        settings.message = Some((false, "saved".into()));
                    }
                    Err(error) => settings.message = Some((true, error)),
                }
            }
        }
        if close {
            self.close_overlay();
        } else {
            self.sync_key_table();
        }
        self.last_frame.clear();
    }

    pub(super) fn settings(&mut self) {
        self.overlay = Some(Overlay::Settings(settings_state(
            crate::app_config::document(),
        )));
        self.last_frame.clear();
    }

    pub(super) fn help(&mut self) {
        self.overlay = Some(Overlay::Help);
        self.last_frame.clear();
    }

    /// `u`: recently closed sessions and windows, newest preselected.
    pub(super) fn undo(&mut self) {
        // A lowered limit shows at once; the file trims on the next close.
        let limit = self.settings.settings.tmux_management_undo_history;
        let mut entries = self
            .snapshot
            .as_ref()
            .map(|store| store.closed())
            .unwrap_or_default();
        entries.truncate(limit);
        self.overlay = Some(Overlay::Undo {
            sel: 0,
            entries,
            search: Search::default(),
            forget: None,
        });
        self.last_frame.clear();
    }
}

/// Indexes of the entries whose label or summary matches the search.
fn undo_matches(entries: &[crate::snapshot::Closed], search: &Search) -> Vec<usize> {
    (0..entries.len())
        .filter(|&index| {
            let entry = &entries[index];
            search.matches(&undo_label(entry)) || search.matches(&undo_summary(entry))
        })
        .collect()
}

/// `work` for a session, `work:2` for a window or a pane in it.
fn undo_kind(entry: &crate::snapshot::Closed) -> &'static str {
    if entry.is_session() {
        "session"
    } else if entry.is_pane() {
        "pane"
    } else {
        "window"
    }
}

fn undo_label(entry: &crate::snapshot::Closed) -> String {
    match &entry.session.windows[..] {
        [window] if !entry.is_session() => {
            crate::snapshot::window_key(&entry.session.name, window.index)
        }
        _ => entry.session.name.clone(),
    }
}

/// `3 windows, 4 panes, 2 agents` for a session, `2 panes` for a window, and the agent
/// (or `shell`) and directory name for a pane: `claude · repo`.
fn undo_summary(entry: &crate::snapshot::Closed) -> String {
    if let Some(pane) = entry.pane() {
        let dir = Path::new(&pane.path)
            .file_name()
            .map_or(pane.path.clone(), |name| name.to_string_lossy().into());
        return format!("{} · {dir}", pane.agent.as_deref().unwrap_or("shell"));
    }
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let windows = &entry.session.windows;
    let panes = plural(windows.iter().map(|w| w.panes.len()).sum(), "pane");
    let mut summary = if entry.is_session() {
        format!("{}, {panes}", plural(windows.len(), "window"))
    } else {
        panes
    };
    let agents = crate::snapshot::agents(std::slice::from_ref(&entry.session));
    if agents > 0 {
        summary.push_str(&format!(", {}", plural(agents, "agent")));
    }
    summary
}

/// Local day heading (`today` or `YYYY-MM-DD`) and `HH:MM`.
fn clock(time: u64, now: u64) -> (String, String) {
    let local = |secs: u64| {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = !unsafe { libc::localtime_r(&(secs as libc::time_t), &mut tm) }.is_null();
        ok.then_some(tm)
    };
    let (Some(tm), Some(today)) = (local(time), local(now)) else {
        return ("--".into(), "--:--".into());
    };
    let day = if (tm.tm_year, tm.tm_yday) == (today.tm_year, today.tm_yday) {
        "today".into()
    } else {
        format!(
            "{}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        )
    };
    (day, format!("{:02}:{:02}", tm.tm_hour, tm.tm_min))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_document() -> Document {
        Document {
            path: Default::default(),
            existed: false,
            source: "version = 1\n".into(),
        }
    }

    fn settings_header(cols: usize) -> String {
        TopBar::new(&crate::app_config::Palette::default(), false, false).overlay("settings", cols)
    }

    #[test]
    fn undo_rows_name_the_branch_and_summarize_it() {
        use crate::snapshot::{Closed, Pane, Session, Window};
        let window = |index, agents: &[Option<&str>]| Window {
            index,
            panes: agents
                .iter()
                .map(|agent| Pane {
                    agent: agent.map(str::to_string),
                    ..Pane::default()
                })
                .collect(),
            ..Window::default()
        };
        let session = Closed {
            id: "$3".into(),
            session: Session {
                name: "work".into(),
                windows: vec![
                    window(0, &[Some("claude"), None]),
                    window(1, &[Some("codex")]),
                    window(2, &[None]),
                ],
                ..Session::default()
            },
            ..Closed::default()
        };
        assert_eq!(undo_label(&session), "work");
        assert_eq!(undo_summary(&session), "3 windows, 4 panes, 2 agents");
        let closed_window = Closed {
            id: "@7".into(),
            session: Session {
                name: "play".into(),
                windows: vec![Window {
                    id: "@7".into(),
                    ..window(2, &[None, None])
                }],
                ..Session::default()
            },
            ..Closed::default()
        };
        assert_eq!(undo_label(&closed_window), "play:2");
        assert_eq!(undo_summary(&closed_window), "2 panes");
        let mut pane_window = window(2, &[Some("claude")]);
        pane_window.panes[0].id = "%4".into();
        pane_window.panes[0].path = "/src/repo".into();
        let closed_pane = Closed {
            id: "%4".into(),
            session: Session {
                name: "play".into(),
                windows: vec![pane_window],
                ..Session::default()
            },
            ..Closed::default()
        };
        assert_eq!(undo_label(&closed_pane), "play:2");
        assert_eq!(undo_summary(&closed_pane), "claude · repo");
        let entries = [session, closed_window, closed_pane];
        let mut search = Search::default();
        assert_eq!(undo_matches(&entries, &search), [0, 1, 2]);
        assert_eq!(search.key(&Key::Search, true), Some(true));
        assert!(search.editing);
        for text in ["PLAY", ":2"] {
            search.key(&Key::Text(text.into()), false);
        }
        assert_eq!(undo_matches(&entries, &search), [1, 2]);
        search.key(&Key::ClearSearch, false);
        search.key(&Key::Text("Repo".into()), false);
        assert_eq!(undo_matches(&entries, &search), [2]);
        assert_eq!(search.key(&Key::Jump, false), Some(true));
        assert!(!search.editing && search.active());
        // Applied: navigation and restore keys fall through to the list.
        assert_eq!(search.key(&Key::Down, false), None);
        assert_eq!(search.key(&Key::Jump, false), None);
        search.key(&Key::Search, true);
        search.key(&Key::Text("x".into()), false);
        assert!(undo_matches(&entries, &search).is_empty());
        assert_eq!(search.key(&Key::Close, false), Some(true));
        assert!(!search.active() && !search.editing);
        assert_eq!(undo_matches(&entries, &search), [0, 1, 2]);
        assert_eq!(search.key(&Key::Close, false), None);
        assert_eq!(clock(0, 0).0, "today");
        assert_eq!(clock(0, 0).1.len(), 5);
        assert_eq!(clock(0, 2 * 86_400).0.len(), 10); // YYYY-MM-DD
    }

    #[test]
    fn names_are_limited_by_characters_without_splitting_utf8() {
        let mut name = TextEdit::with_limit("界".repeat(127), 128);
        name.push("界x\n");
        assert_eq!(name.value().chars().count(), 128);
        assert!(name.value().ends_with('界'));
    }

    #[test]
    fn picker_selection_survives_refreshes() {
        // Row 0 is the auto-update toggle; release rows start at 1.
        let tags = vec!["v3".into(), "v2".into(), "v1".into()];
        assert_eq!(picker_sel(&tags, "v2", None, 0), 2);
        assert_eq!(picker_sel(&tags, "v2", Some(AUTO_UPDATE_ROW), 2), 0);

        let reordered = vec!["v4".into(), "v3".into(), "v1".into(), "v2".into()];
        assert_eq!(picker_sel(&reordered, "v2", Some("v1"), 3), 3);
        assert_eq!(picker_sel(&reordered, "v2", Some("missing"), 1), 1);

        let shrunk = vec!["v3".into()];
        assert_eq!(picker_sel(&shrunk, "v2", Some("missing"), 9), 1);
        assert_eq!(picker_sel(&[], "v2", None, 9), 0);
    }

    #[test]
    fn picker_limits_valid_releases_and_keeps_the_chosen_tag() {
        let dir = std::env::temp_dir().join(format!("agenmux-picker-{}", std::process::id()));
        let file = dir.join("target/release/.agenmux-tags");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "vnext\nv9\nv8-rc1\nv7\n").unwrap();
        let tags = picker_tags(&dir);
        assert_eq!(tags, ["v9", "v8-rc1", "v7"]);
        std::fs::write(
            &file,
            "v11\nvnext\nv10\nv9\nv8-rc1\nv7\nv6\nv5\nv4\nv3\nv2\nv1\n",
        )
        .unwrap();
        let refreshed = picker_tags(&dir);
        assert_eq!(refreshed.len(), 10);
        assert_eq!(refreshed.last().unwrap(), "v2");
        assert_eq!(picker_sel(&refreshed, "v9", Some(&tags[1]), 2), 4);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_command_hints_follow_bindings_but_editor_hints_stay_fixed() {
        let file = crate::app_config::parse("[keys.normal]\ndown=['n']\nup=['p']\njump=['Tab']\nsearch=['?']\nhelp=[]\nreset=['x']\nclose=['z']\n").unwrap();
        let mut effective = crate::app_config::resolve(&file, &Default::default()).unwrap();
        let mut settings = settings_state(Ok(empty_document()));
        let palette = crate::app_config::Palette::default();
        let render = |settings: &mut Settings, effective: &crate::app_config::AppConfig| {
            render_settings(
                settings,
                effective,
                &palette,
                true,
                &settings_header(120),
                120,
                40,
            )
            .0
        };
        let frame = render(&mut settings, &effective);
        for hint in ["n/p move", "Tab edit", "? search", "z/x back"] {
            assert!(frame.contains(hint), "{frame}");
        }
        for stale in ["j/k", "Enter edit", "/ search", "Esc back"] {
            assert!(!frame.contains(stale), "{frame}");
        }
        settings.search.query = "display".into();
        let frame = render(&mut settings, &effective);
        assert!(
            frame.contains("? refine") && frame.contains("z/x clear"),
            "{frame}"
        );
        settings.confirm = true;
        let frame = render(&mut settings, &effective);
        assert!(frame.contains("Tab confirm · z/x cancel"), "{frame}");
        settings.confirm = false;
        settings.document = None;
        settings.message = Some((true, "invalid document".into()));
        let frame = render(&mut settings, &effective);
        assert!(frame.contains("z/x back"), "{frame}");
        settings.document = Some(empty_document());
        settings.message = None;
        settings.search.query.clear();
        settings.edit = Some(SettingEdit {
            name: "test".into(),
            kind: ValueKind::Glob,
            editor: Editor::TextEdit(TextEdit::new("value".into())),
        });
        assert!(render(&mut settings, &effective).contains("Enter apply · Esc cancel"));
        settings.edit = None;
        for action in [
            Action::Down,
            Action::Up,
            Action::Jump,
            Action::Search,
            Action::Close,
            Action::Reset,
        ] {
            effective.normal.get_mut(&action).unwrap().clear();
        }
        let frame = render(&mut settings, &effective);
        assert!(!frame.contains(" · "), "unbound footer: {frame}");
    }

    #[test]
    fn settings_frames_fit_wide_narrow_and_tiny_views() {
        let effective =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        for (cols, rows) in [(100, 30), (40, 16), (24, 7)] {
            let mut settings = Settings {
                sel: 0,
                scroll: 0,
                document: Some(empty_document()),
                edit: None,
                search: Search::default(),
                confirm: false,
                message: None,
            };
            let (frame, targets) = render_settings(
                &mut settings,
                &effective,
                &crate::app_config::Palette::default(),
                true,
                &settings_header(cols),
                cols,
                rows,
            );
            assert!(frame.lines().count() <= rows);
            assert_eq!(targets.len(), frame.lines().count().saturating_sub(1));
            assert!(targets.iter().any(Option::is_some));
            assert_eq!(targets.iter().flatten().next(), Some(&MOUSE_SEARCH));
            assert!(frame.lines().all(|line| line.chars().count() <= cols + 20));
            assert!(frame.contains("agenmux"));
            if rows >= 16 {
                assert!(frame.contains("q/esc back"), "{frame}");
                settings.message = Some((false, "saved".into()));
                let (saved, _) = render_settings(
                    &mut settings,
                    &effective,
                    &crate::app_config::Palette::default(),
                    true,
                    &settings_header(cols),
                    cols,
                    rows,
                );
                assert!(saved.contains("saved"), "{saved}");
            }
            settings.sel = settings_rows(settings.source(), &effective).len();
            let (end, _) = render_settings(
                &mut settings,
                &effective,
                &crate::app_config::Palette::default(),
                true,
                &settings_header(cols),
                cols,
                rows,
            );
            assert!(end.contains("Revert to defaults"));
        }
    }

    #[test]
    fn settings_search_matches_names_and_keeps_category_headers() {
        let effective =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        let mut settings = settings_state(Ok(empty_document()));
        settings.search.query = "sidebar".into();
        let visible = visible_settings_rows(&settings, &effective);
        assert_eq!(
            visible
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            vec!["display.sidebar_width", "display.sidebar_position"]
        );
        let (frame, _) = render_settings(
            &mut settings,
            &effective,
            &crate::app_config::Palette::default(),
            true,
            &settings_header(80),
            80,
            20,
        );
        assert!(frame.contains("Display"), "{frame}");
        assert!(frame.contains("\u{1b}[7m Display "), "{frame}");
        assert!(frame.contains("sidebar_width"), "{frame}");

        settings.search.query = "show_frame".into();
        let visible = visible_settings_rows(&settings, &effective);
        assert_eq!(visible[0].name, "display.show_frame");
        assert_eq!(setting_group(&visible[0].name), "Display");
        assert_eq!(setting_label(&visible[0].name), "show_frame");
        assert_eq!(visible[0].kind.choices(), None);
        assert_eq!(visible[0].initial, "true");
        assert_eq!(toggled_value(&visible[0]), Some("false"));
        let toggled = crate::app_config::edit_document(
            settings.source(),
            &visible[0].name,
            toggled_value(&visible[0]),
        )
        .unwrap();
        let toggled = crate::app_config::parse(&toggled)
            .and_then(|file| crate::app_config::resolve(&file, &Default::default()))
            .unwrap();
        assert!(!toggled.show_frame);
        let hidden = SettingRow {
            name: visible[0].name.clone(),
            kind: visible[0].kind,
            persisted: "false".into(),
            initial: "false".into(),
            effective: "false".into(),
            source: "file".into(),
        };
        assert_eq!(toggled_value(&hidden), Some("true"));
        let width = settings_rows(settings.source(), &effective)
            .into_iter()
            .find(|row| row.name == "display.sidebar_width")
            .unwrap();
        assert_eq!(toggled_value(&width), None);
        assert!(matches!(width.edit().editor, Editor::TextEdit(_)));
        assert_eq!(width.initial, "30");

        settings.search.query = "glyphs".into();
        let glyphs = visible_settings_rows(&settings, &effective);
        let Editor::Select(mut choices) = glyphs[0].edit().editor else {
            panic!("glyphs needs a choice of glyph sets");
        };
        assert_eq!(choices.value(), "rich");
        choices.move_by(1);
        assert_eq!(choices.value(), "plain");

        settings.search.query = "animate".into();
        let animations = visible_settings_rows(&settings, &effective);
        assert_eq!(
            animations
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["display.animate", "display.animate_text"]
        );
        assert_eq!(setting_label(&animations[0].name), "animate");
        assert_eq!(setting_label(&animations[1].name), "animate_text");
        let text_off = crate::app_config::edit_document(
            settings.source(),
            &animations[1].name,
            toggled_value(&animations[1]),
        )
        .and_then(|text| crate::app_config::parse(&text))
        .and_then(|file| crate::app_config::resolve(&file, &Default::default()))
        .unwrap();
        assert!(text_off.animate && !text_off.animate_text);
        let disabled = crate::app_config::edit_document(
            settings.source(),
            &animations[0].name,
            toggled_value(&animations[0]),
        )
        .and_then(|text| crate::app_config::parse(&text))
        .and_then(|file| crate::app_config::resolve(&file, &Default::default()))
        .unwrap();
        assert!(!disabled.animate);

        settings.search.query = "split".into();
        assert!(visible_settings_rows(&settings, &effective).is_empty());
        let (empty, _) = render_settings(
            &mut settings,
            &effective,
            &crate::app_config::Palette::default(),
            true,
            &settings_header(80),
            80,
            20,
        );
        assert!(empty.contains("No settings match"), "{empty}");
    }

    #[test]
    fn settings_revert_confirmation_names_overrides_and_preserves_raw_globs() {
        let effective =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        let mut settings = Settings {
            sel: 0,
            scroll: 0,
            document: Some(empty_document()),
            edit: None,
            search: Search::default(),
            confirm: true,
            message: None,
        };
        let (frame, _) = render_settings(
            &mut settings,
            &effective,
            &crate::app_config::Palette::default(),
            true,
            &settings_header(50),
            50,
            14,
        );
        assert!(frame.contains("Revert to defaults"));
        assert!(frame.contains("CLI and tmux overrides remain effective"));
        let source = "[behavior]\nhide_windows = 'a\\b'\n";
        let raw_config = crate::app_config::parse(source)
            .and_then(|file| crate::app_config::resolve(&file, &Default::default()))
            .unwrap();
        let raw_row = settings_rows(source, &raw_config)
            .into_iter()
            .find(|row| row.name == "behavior.hide_windows")
            .unwrap();
        assert_eq!(raw_row.initial, "a\\b");
        let value = raw_row.kind.toml(&raw_row.initial).unwrap();
        let edited = crate::app_config::edit_document(source, &raw_row.name, Some(&value)).unwrap();
        let round_trip = crate::app_config::parse(&edited)
            .and_then(|file| crate::app_config::resolve(&file, &Default::default()))
            .unwrap();
        assert_eq!(round_trip.hide_windows.as_deref(), Some("a\\b"));
        assert_eq!(setting_label("keys.normal.down"), "normal.down");
        assert_eq!(setting_label("keys.search.down"), "search.down");
        let file = crate::app_config::parse("[display]\nsidebar_width = 44\n").unwrap();
        let options =
            std::collections::BTreeMap::from([("@agenmux-width".to_string(), "55".to_string())]);
        let overridden = crate::app_config::resolve(&file, &options).unwrap();
        let row = settings_rows("[display]\nsidebar_width = 44\n", &overridden)
            .into_iter()
            .find(|row| row.name == "display.sidebar_width")
            .unwrap();
        assert_eq!(
            (row.persisted.as_str(), row.effective.as_str()),
            ("44", "55")
        );
        assert_eq!(row.source, "tmux @agenmux-width");
    }

    #[test]
    fn quick_launcher_settings_keep_command_arguments_structured() {
        assert_eq!(
            setting_group("quick_launchers.nvim.command"),
            "Quick launchers"
        );
        assert_eq!(
            setting_label("quick_launchers.nvim.command"),
            "nvim.command"
        );
        let source = "[quick_launchers.nvim]\nargs = [\"--clean\"]\n";
        let effective = crate::app_config::resolve(
            &crate::app_config::parse(source).unwrap(),
            &Default::default(),
        )
        .unwrap();
        let row = settings_rows(source, &effective)
            .into_iter()
            .find(|row| row.name == "quick_launchers.nvim.args")
            .unwrap();
        assert_eq!(row.persisted, "[\"--clean\"]");
        assert_eq!(row.initial, "[\"--clean\"]");
        assert_eq!(row.source, "file");
    }

    #[test]
    fn invalid_settings_document_is_read_only() {
        let effective =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        let error = crate::app_config::parse("[invalid").unwrap_err();
        let mut settings = settings_state(Err(error));
        assert!(settings.document.is_none());

        let (frame, _) = render_settings(
            &mut settings,
            &effective,
            &crate::app_config::Palette::default(),
            true,
            &settings_header(50),
            50,
            14,
        );

        assert!(frame.contains("error:"));
        assert!(frame.contains("q/esc back"));
        assert!(!frame.contains("Enter edit"));
        assert!(!frame.contains("Revert to defaults"));
    }

    #[test]
    fn closed_settings_expand_inline() {
        let effective =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        assert_eq!(
            select_move(&Key::Text("j".into()), &effective.normal),
            Some(1)
        );
        assert_eq!(
            select_move(&Key::Text("k".into()), &effective.normal),
            Some(-1)
        );
        assert_eq!(select_move(&Key::Text("q".into()), &effective.normal), None);
        let rows = settings_rows("version = 1\n", &effective);
        let sel = rows
            .iter()
            .position(|row| row.name == "display.mode")
            .unwrap();
        let mut settings = Settings {
            sel,
            scroll: 0,
            document: Some(empty_document()),
            edit: Some(rows[sel].edit()),
            search: Search::default(),
            confirm: false,
            message: None,
        };

        let (frame, targets) = render_settings(
            &mut settings,
            &effective,
            &crate::app_config::Palette::default(),
            true,
            &settings_header(50),
            50,
            19,
        );

        assert!(frame.contains("Display"), "{frame}");
        assert!(frame.contains("mode: split"), "{frame}");
        assert!(frame.contains("❯ split"), "{frame}");
        assert!(frame.contains("  popup"), "{frame}");
        assert!(targets.contains(&Some(SETTINGS_MOUSE_OPTION)));
        assert!(targets.contains(&Some(SETTINGS_MOUSE_OPTION + 1)));
        let total = settings_rows("version = 1\n", &effective).len() + 1;
        assert!(matches!(
            settings_mouse_key(&mut settings, Key::Select(SETTINGS_MOUSE_OPTION + 1), total),
            Key::Other
        ));
        assert!(matches!(
            settings_mouse_key(&mut settings, Key::Open(SETTINGS_MOUSE_OPTION + 1), total),
            Key::Jump
        ));
        let Some(SettingEdit {
            editor: Editor::Select(select),
            ..
        }) = &settings.edit
        else {
            panic!("select editor closed")
        };
        assert_eq!(select.value(), "popup");
    }

    #[test]
    fn settings_mouse_selects_opens_searches_and_scrolls() {
        let effective =
            crate::app_config::resolve(&Default::default(), &Default::default()).unwrap();
        let mut settings = settings_state(Ok(empty_document()));
        let total = settings_rows(settings.source(), &effective).len() + 1;

        assert!(matches!(
            settings_mouse_key(&mut settings, Key::Select(2), total),
            Key::Other
        ));
        assert_eq!(settings.sel, 2);
        // A second single click on the selected row still only selects.
        assert!(matches!(
            settings_mouse_key(&mut settings, Key::Select(2), total),
            Key::Other
        ));
        assert!(matches!(
            settings_mouse_key(&mut settings, Key::Open(3), total),
            Key::Jump
        ));
        assert_eq!(settings.sel, 3);
        assert!(matches!(
            settings_mouse_key(&mut settings, Key::Select(MOUSE_SEARCH), total),
            Key::Search
        ));
        assert_eq!(select_move(&Key::WheelUp, &effective.normal), Some(-1));
        assert_eq!(select_move(&Key::WheelDown, &effective.normal), Some(1));
    }

    #[test]
    fn overlay_lists_share_the_mouse_model() {
        let mut sel = 0;
        assert!(matches!(mouse_key(&mut sel, Key::Select(2), 3), Key::Other));
        assert_eq!(sel, 2);
        assert!(matches!(mouse_key(&mut sel, Key::Select(2), 3), Key::Other));
        assert!(matches!(mouse_key(&mut sel, Key::Open(1), 3), Key::Jump));
        assert_eq!(sel, 1);
        assert!(matches!(mouse_key(&mut sel, Key::Open(3), 3), Key::Other));
        assert!(matches!(
            mouse_key(&mut sel, Key::Select(MOUSE_SEARCH), 3),
            Key::Search
        ));
        assert_eq!(sel, 1, "out-of-range and search clicks keep the selection");
        assert!(matches!(mouse_key(&mut sel, Key::Down, 3), Key::Down));
        assert_eq!(
            click_rows(&[None, Some(0), Some(4)]),
            "-\n=\t0\t0\n=\t4\t0\n"
        );
    }
}

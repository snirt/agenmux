//! The ordered settings shared by the effective report, reference and editor.
//! Values (including the defaults shown in help) come from resolved configs.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Bool,
    Choice(&'static [&'static str]),
    Cells,
    AutoHeight,
    History,
    Timeout,
    Glob,
    Color,
    Binding,
    LauncherText(&'static str),
    Arguments,
}

use ValueKind::{Arguments, Binding, Bool, Cells, Choice, Glob, History, LauncherText, Timeout};

pub(super) struct Field<T = AppConfig> {
    pub name: &'static str,
    pub kind: ValueKind,
    pub read: fn(&T) -> String,
    pub hint: &'static str,
}

impl<T> Field<T> {
    const fn new(name: &'static str, kind: ValueKind, read: fn(&T) -> String) -> Self {
        Self {
            name,
            kind,
            read,
            hint: "",
        }
    }

    const fn hint(mut self, text: &'static str) -> Self {
        self.hint = text;
        self
    }
}

pub(super) const FIELDS: &[Field] = &[
    Field::new("display.mode", Choice(DisplayMode::VALUES), |c| {
        c.mode.as_str().into()
    }),
    Field::new("display.show_all_panes", Bool, |c| {
        c.show_all_panes.to_string()
    }),
    Field::new("display.show_frame", Bool, |c| c.show_frame.to_string()),
    Field::new("display.sidebar_width", Cells, |c| {
        c.sidebar_width.to_string()
    }),
    Field::new(
        "display.sidebar_position",
        Choice(SidebarPosition::VALUES),
        |c| c.sidebar_position.as_str().into(),
    ),
    Field::new("display.popup_width", Cells, |c| c.popup_width.to_string()),
    Field::new("display.popup_height", ValueKind::AutoHeight, |c| {
        match c.popup_height {
            PopupHeight::Auto(value) => value.as_str().into(),
            PopupHeight::Cells(n) => n.to_string(),
        }
    }),
    Field::new("display.agent_label", Choice(AgentLabel::VALUES), |c| {
        c.agent_label.as_str().into()
    }),
    Field::new("display.animate", Bool, |c: &AppConfig| {
        c.animate.to_string()
    })
    .hint("all sidebar motion"),
    Field::new("display.animate_text", Bool, |c: &AppConfig| {
        c.animate_text.to_string()
    })
    .hint("row shine and pulse"),
    Field::new("display.glyphs", Choice(Glyphs::VALUES), |c: &AppConfig| {
        c.glyphs.as_str().into()
    })
    .hint("no braille/Nerd Font"),
    Field::new("behavior.notifications", Bool, |c| {
        c.notifications.to_string()
    }),
    Field::new("behavior.auto_update", Bool, |c| c.auto_update.to_string()),
    Field::new("behavior.hide_windows", Glob, |c| {
        c.hide_windows
            .as_deref()
            .map_or_else(|| "(unset)".into(), escaped)
    }),
    Field::new("tmux_management.enabled", Bool, |c| {
        c.tmux_management_enabled.to_string()
    }),
    Field::new("tmux_management.confirm_delete", Bool, |c| {
        c.tmux_management_confirm_delete.to_string()
    }),
    Field::new("tmux_management.resume_agents", Bool, |c| {
        c.tmux_management_resume_agents.to_string()
    }),
    Field::new("tmux_management.undo_history", History, |c| {
        c.tmux_management_undo_history.to_string()
    }),
    Field::new("theme.base", Choice(ThemeBase::VALUES), |c| {
        c.theme.base.unwrap_or(ThemeBase::Dark).as_str().into()
    }),
];

// The dynamic theme roles precede [keys] in the report.
pub(super) const TIMEOUT: Field = Field::new("keys.sequence_timeout_ms", Timeout, |c| {
    c.sequence_timeout_ms.to_string()
});

pub(super) const LAUNCHER_FIELDS: &[Field<QuickLauncher>] = &[
    Field::new(
        "sequence",
        LauncherText("1-2 ASCII letters or digits"),
        |l| l.sequence.clone(),
    ),
    Field::new("label", LauncherText("help text"), |l| l.label.clone()),
    Field::new("command", LauncherText("executable name or path"), |l| {
        l.command.clone()
    }),
    Field::new("args", Arguments, |l| {
        let mut args = toml_edit::Array::new();
        for arg in &l.args {
            args.push(arg.as_str());
        }
        args.to_string()
    }),
    Field::new(
        "working_directory",
        Choice(LauncherWorkingDirectory::VALUES),
        |l| l.working_directory.as_str().into(),
    ),
    Field::new("enabled", Bool, |l| l.enabled.to_string()),
];

pub struct Row {
    pub name: String,
    pub kind: ValueKind,
    pub value: String,
    pub source: String,
}

impl Row {
    /// The terminal-safe report may escape user text or show a placeholder.
    /// An edit starts with the actual value accepted by the file schema.
    pub fn initial(&self, config: &AppConfig) -> String {
        match self.kind {
            Glob => config.hide_windows.clone().unwrap_or_default(),
            Binding if self.value == "(unbound)" => String::new(),
            ValueKind::Color if self.value == "terminal" => "default".into(),
            _ => self.value.clone(),
        }
    }
}

pub fn rows(config: &AppConfig) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut push = |name: String, kind, value| {
        let source = config
            .sources
            .get(&name)
            .cloned()
            .unwrap_or_else(|| "default".into());
        rows.push(Row {
            name,
            kind,
            value,
            source,
        });
    };
    for field in FIELDS {
        push(field.name.into(), field.kind, (field.read)(config));
    }
    for (role, ink) in Palette::resolve(&config.theme).roles() {
        push(
            format!("theme.colors.{role}"),
            ValueKind::Color,
            ink.describe(),
        );
    }
    push(TIMEOUT.name.into(), TIMEOUT.kind, (TIMEOUT.read)(config));
    for (mode, bindings) in [("normal", &config.normal), ("search", &config.search)] {
        for (action, chords) in bindings {
            let value = if chords.is_empty() {
                "(unbound)".to_owned()
            } else {
                chords
                    .iter()
                    .map(|c| c.tmux_name())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            push(
                format!("keys.{mode}.{action:?}").to_lowercase(),
                Binding,
                value,
            );
        }
    }
    for launcher in &config.quick_launchers {
        for field in LAUNCHER_FIELDS {
            let name = format!("quick_launchers.{}.{}", launcher.id, field.name);
            push(name, field.kind, (field.read)(launcher));
        }
    }
    rows
}

impl ValueKind {
    pub fn choices(self) -> Option<&'static [&'static str]> {
        match self {
            Choice(options) => Some(options),
            _ => None,
        }
    }

    /// Convert the editor's text to one TOML value. `edit_document` checks
    /// the resulting document, including interactions with other settings.
    pub fn toml(self, buffer: &str) -> Result<String, String> {
        let value = buffer.trim();
        let string = || Ok(toml_edit::Value::from(value).to_string());
        match self {
            Bool => match value {
                "true" | "false" => Ok(value.into()),
                _ => Err("expected true or false".into()),
            },
            Choice(options) if !options.contains(&value) => {
                Err(format!("expected {}", options.join(" or ")))
            }
            ValueKind::AutoHeight if AutoHeight::VALUES.contains(&value) => string(),
            Cells | ValueKind::AutoHeight => bounded(value, 1, MAX_CELLS),
            History => bounded(value, 0, MAX_UNDO_HISTORY),
            Timeout => value
                .parse::<u64>()
                .ok()
                .filter(|ms| *ms > 0)
                .map(|ms| ms.to_string())
                .ok_or_else(|| "expected a positive integer".into()),
            Binding => {
                let mut array = toml_edit::Array::new();
                if value == "," {
                    array.push(value);
                } else if !value.is_empty() {
                    for chord in value.split(',').map(str::trim) {
                        KeyChord::parse(chord).map_err(str::to_string)?;
                        array.push(chord);
                    }
                }
                Ok(array.to_string())
            }
            Arguments => {
                let error = || "expected a TOML array of strings".to_string();
                let document = format!("args = {value}\n")
                    .parse::<toml_edit::DocumentMut>()
                    .map_err(|_| error())?;
                let array = document
                    .get("args")
                    .and_then(toml_edit::Item::as_array)
                    .filter(|args| args.iter().all(|item| item.is_str()))
                    .ok_or_else(error)?;
                Ok(array.to_string().trim().to_owned())
            }
            ValueKind::Color => value
                .parse::<u8>()
                .map_or_else(|_| string(), |n| Ok(n.to_string())),
            Choice(_) | Glob | LauncherText(_) => string(),
        }
    }
}

fn bounded(value: &str, min: u16, max: u16) -> Result<String, String> {
    value
        .parse::<u16>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .map(|n| n.to_string())
        .ok_or_else(|| format!("expected {min}..={max}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_values_use_the_resolved_fields_types_and_bounds() {
        let config = resolve(&FileConfig::default(), &BTreeMap::new()).unwrap();
        let rows = rows(&config);
        let field = |name: &str| rows.iter().find(|row| row.name == name).unwrap();
        let setting_value = |name: &str, value: &str| field(name).kind.toml(value);
        assert_eq!(setting_value("display.sidebar_width", "44").unwrap(), "44");
        assert_eq!(
            setting_value("display.sidebar_width", "0044").unwrap(),
            "44"
        );
        assert!(setting_value("display.sidebar_width", "0").is_err());
        assert_eq!(
            setting_value("keys.normal.down", "j, Down").unwrap(),
            "[\"j\", \"Down\"]"
        );
        assert_eq!(setting_value("keys.normal.down", ",").unwrap(), "[\",\"]");
        assert_eq!(
            setting_value("keys.sequence_timeout_ms", " 3000 ").unwrap(),
            "3000"
        );
        for invalid in ["0", "-1", "1.5", "j", ""] {
            assert_eq!(
                setting_value("keys.sequence_timeout_ms", invalid).unwrap_err(),
                "expected a positive integer"
            );
        }
        for (value, saved) in [(" 0 ", "0"), ("100", "100")] {
            assert_eq!(
                setting_value("tmux_management.undo_history", value).unwrap(),
                saved
            );
        }
        for invalid in ["101", "-1", "x", ""] {
            assert_eq!(
                setting_value("tmux_management.undo_history", invalid).unwrap_err(),
                "expected 0..=100"
            );
        }
        assert_eq!(
            setting_value("theme.colors.header_bg", "0007").unwrap(),
            "7"
        );

        assert_eq!(field("behavior.hide_windows").initial(&config), "");
        assert_eq!(field("quick_launchers.nvim.enabled").kind, Bool);
        assert_eq!(
            field("quick_launchers.nvim.working_directory")
                .kind
                .choices(),
            Some(["selected", "tmux"].as_slice())
        );
        let args = field("quick_launchers.nvim.args").kind;
        assert_eq!(
            args.toml(r#"["two words", "quote's"]"#).unwrap(),
            r#"["two words", "quote's"]"#
        );
        assert!(args.toml("[1]").is_err());
    }
}

//! `agenmux config` help, validation, and effective-settings output.

use super::*;

/// Lay names out in aligned columns so a long list stays readable in a pane
/// narrower than the list itself.
fn columns(names: &[&str], per_row: usize, indent: &str) -> String {
    let width = names.iter().map(|name| name.len()).max().unwrap_or(0);
    names
        .chunks(per_row)
        .map(|row| {
            let cells: Vec<String> = row.iter().map(|name| format!("{name:width$}")).collect();
            format!("{indent}{}", cells.join("  ").trim_end())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn field_help<T>(field: &settings::Field<T>, defaults: &T) -> String {
    let name = field.name.rsplit('.').next().unwrap();
    let mut description = match field.kind {
        ValueKind::Bool => "true | false".to_owned(),
        ValueKind::Choice(options) => options.join(" | "),
        ValueKind::Cells => format!("1..={MAX_CELLS} cells"),
        ValueKind::AutoHeight => {
            format!("\"{}\" or 1..={MAX_CELLS} cells", AutoHeight::Auto.as_str())
        }
        ValueKind::History => format!("0..={MAX_UNDO_HISTORY} closed branches kept"),
        ValueKind::Timeout => "positive integer milliseconds".into(),
        ValueKind::Glob => "glob filtering the prefix+w picker".into(),
        ValueKind::LauncherText(label) => label.into(),
        ValueKind::Arguments => "array of strings".into(),
        ValueKind::Color | ValueKind::Binding => unreachable!("dynamic rows have section help"),
    };
    if !field.hint.is_empty() {
        description.push_str(": ");
        description.push_str(field.hint);
    }
    let default = match field.kind {
        ValueKind::LauncherText(_) => "required".into(),
        ValueKind::Glob => "unset".into(),
        _ => (field.read)(defaults),
    };
    format!("  {name:<21}{description:<35}({default})")
}

fn reference() -> String {
    let defaults = resolve(&FileConfig::default(), &BTreeMap::new()).expect("valid defaults");
    let section = |prefix: &str| {
        settings::FIELDS
            .iter()
            .filter(|field| field.name.starts_with(prefix))
            .map(|field| field_help(field, &defaults))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let launcher = QuickLauncher::custom("<id>", &QuickLauncherConfig::default());
    let launcher_fields = settings::LAUNCHER_FIELDS
        .iter()
        .map(|field| field_help(field, &launcher))
        .collect::<Vec<_>>()
        .join("\n");
    // One `action  default chords` row per binding, so the defaults are visible
    // without opening the example file.
    let bindings = |map: &Keymap| {
        map.iter()
            .map(|(action, chords)| {
                let action = format!("{action:?}").to_lowercase();
                let chords: Vec<String> = chords.iter().map(|chord| chord.tmux_name()).collect();
                format!("  {action:<20} ({})", chords.join(", "))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        r##"Usage: agenmux config [check [--effective [--all]] | reload]

  agenmux config                     Show this reference
  agenmux config check               Validate the config file
  agenmux config check --effective   List changed settings and their source
                                     (--all lists every setting)
  agenmux config reload              Apply an edited file to running sidebars

File:  $XDG_CONFIG_HOME/agenmux/config.toml
       or $HOME/.config/agenmux/config.toml

Every key is optional; a missing key keeps its default (shown in parentheses).
A @agenmux-* tmux option, when set, overrides the file.

[display]
{}

[behavior]
{}

[tmux_management]
{}

[quick_launchers.<id>]
{launcher_fields}

  - Built in: nvim (oe) and lazygit (og). Reusing their ID changes only the
    fields you set; a new ID needs sequence, label and command.
  - enabled = false removes a launcher.
  - Launchers need [tmux_management] enabled; clashing sequences are rejected.

[theme]
{}

[theme.colors]
  Each role takes "default", 0..=255, or "#RRGGBB"; unset roles follow base.
{}

[keys]
{}

[keys.normal]
{}

[keys.search]
{}

  - Each value is a list that replaces the default; [] unbinds the action.
  - Chords: a printable ASCII character, Space, Up, Down, Left, Right, Home,
    End, PageUp, PageDown, Enter, Escape, Tab, BSpace, or C-<key>.
  - Reserved: C-c and C-d always exit; C-@, C-a, C-b and C-l are used
    internally; C-h and C-j are the same as BSpace and Enter.
  - Search mode cannot bind printable characters; they type the query.
  - gg and G jump to the first and last agent; binding g or G replaces them."##,
        section("display."),
        section("behavior."),
        section("tmux_management."),
        section("theme."),
        columns(
            &Palette::resolve(&defaults.theme)
                .roles()
                .map(|(name, _)| name),
            3,
            "  "
        ),
        field_help(&settings::TIMEOUT, &defaults),
        bindings(&defaults.normal),
        bindings(&defaults.search),
    )
}

pub fn help() -> i32 {
    println!("{}", reference());
    0
}

/// Settings the user actually decided: everything a bare default did not.
pub(super) fn customized(rows: &[Row]) -> usize {
    rows.iter()
        .filter(|row| row.source != "default" && row.source != "theme base")
        .count()
}

fn print_table(rows: &[&Row]) {
    let name = rows.iter().map(|r| r.name.len()).max().unwrap_or(0).max(7);
    let value = rows.iter().map(|r| r.value.len()).max().unwrap_or(0).max(5);
    println!("{:name$}  {:value$}  source", "setting", "value");
    for row in rows {
        println!("{:name$}  {:value$}  {}", row.name, row.value, row.source);
    }
}

pub fn effective_check(all: bool) -> i32 {
    match current(None) {
        Ok(config) => {
            if let Some(path) = config_path() {
                println!("{}\n", escaped(&path.to_string_lossy()));
            }
            let all_rows = rows(&config);
            let shown: Vec<&Row> = if all {
                all_rows.iter().collect()
            } else {
                all_rows
                    .iter()
                    .filter(|row| row.source != "default" && row.source != "theme base")
                    .collect()
            };
            if shown.is_empty() {
                println!("every setting is at its default; --all lists them.");
                return 0;
            }
            print_table(&shown);
            let rest = all_rows.len() - shown.len();
            if !all && rest > 0 {
                println!("\n{rest} settings are at their defaults; --all lists every one.");
            }
            0
        }
        Err(e) => {
            eprintln!("agenmux: {e}");
            e.exit_code()
        }
    }
}

/// Standalone validation: no tmux, detector, hook, or update dependencies.
pub fn check() -> i32 {
    let Some(path) = config_path() else {
        println!("no configuration file; using defaults");
        println!("no absolute XDG or HOME root to look in");
        return 0;
    };
    let shown = escaped(&path.to_string_lossy());
    let file = match load_path(&path) {
        Ok(file) => file,
        Err(e) => {
            eprintln!("agenmux: {e}");
            return e.exit_code();
        }
    };
    if !path.exists() {
        println!("no configuration file; using defaults");
        println!("looked for {shown}");
        return 0;
    }
    // No tmux here: count what the file alone decides, not what options win.
    let set = resolve(&file, &Default::default())
        .map(|config| customized(&rows(&config)))
        .unwrap_or(0);
    println!("{shown}: valid");
    match set {
        0 => println!("0 settings differ from the defaults"),
        n => println!(
            "{n} settings differ from the defaults; agenmux config check --effective shows them"
        ),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_reference_agrees_with_effective_defaults_and_editor_values() {
        let config = resolve(&FileConfig::default(), &BTreeMap::new()).unwrap();
        let rows = rows(&config);
        let help = reference();
        for (name, kind, description, default) in [
            ("animate_text", ValueKind::Bool, "true | false", "true"),
            (
                "glyphs",
                ValueKind::Choice(&["rich", "plain"]),
                "rich | plain",
                "rich",
            ),
            ("sidebar_width", ValueKind::Cells, "1..=10000 cells", "30"),
        ] {
            let key = format!("display.{name}");
            let row = rows.iter().find(|row| row.name == key).unwrap();
            assert_eq!(row.kind, kind);
            assert_eq!(row.value, default);
            assert_eq!(row.source, "default");
            let line = help
                .lines()
                .find(|line| line.split_whitespace().next() == Some(name))
                .unwrap();
            assert!(
                line.contains(description) && line.ends_with(&format!("({default})")),
                "{line}"
            );
            let value = row.kind.toml(&row.initial(&config)).unwrap();
            let source = edit_document("", &key, Some(&value)).unwrap();
            let saved = resolve(&parse(&source).unwrap(), &BTreeMap::new()).unwrap();
            let saved = super::rows(&saved)
                .into_iter()
                .find(|row| row.name == key)
                .unwrap();
            assert_eq!(saved.value, row.value);
            assert_eq!(saved.source, "file");
        }
    }
}

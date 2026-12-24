//! Logical keys, built-in and launcher sequences, and per-client prefix state.
mod decode;
mod fifo;
mod terminal;

pub(crate) use decode::{
    protocol_keys, read_key_with_config, read_search_key, read_sequence_key, settings_keys,
};
pub(crate) use fifo::{send_bytes_to, send_text_to, write_fifo};
pub(crate) use terminal::{key_pending, poll_by, poll_inputs, term_size, terminal_owned, RawMode};

use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub(crate) enum Key {
    First,
    Last,
    Sequence(char, Option<String>),
    Owned(Box<Key>, String),
    Up,
    Left,
    Right,
    Home,
    End,
    Delete,
    Select(usize),
    /// Double click: select the row, then activate it like Enter.
    Open(usize),
    Down,
    WheelUp,
    WheelDown,
    Jump,
    Quit,
    Close,
    Help,
    Versions,
    Settings,
    Search,
    Backspace,
    ClearSearch,
    ToggleAttention,
    AllStates,
    TogglePanes,
    ToggleBranch,
    CollapseAll,
    ExpandAll,
    RestoreLayout,
    Undo,
    DismissLayout,
    Mark,
    MarkRange,
    Text(String),
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SequenceAction {
    First,
    CreateWindow,
    CreateSession,
    /// `dd`: resolved to the selected record's scope when it fires.
    Delete,
    DeletePane,
    DeleteWindow,
    DeleteSession,
    Rename,
    RenamePane,
    RenameWindow,
    RenameSession,
    /// `yy`: copy the selected record's tmux reference.
    Copy,
}

#[derive(Clone, Copy)]
pub(crate) struct BuiltinSequence {
    pub sequence: &'static str,
    pub action: SequenceAction,
    pub label: &'static str,
    mutation: bool,
}

pub(crate) const BUILTIN_SEQUENCES: &[BuiltinSequence] = &[
    BuiltinSequence {
        sequence: "gg",
        action: SequenceAction::First,
        label: "first visible pane",
        mutation: false,
    },
    BuiltinSequence {
        sequence: "cc",
        action: SequenceAction::CreateWindow,
        label: "create window",
        mutation: true,
    },
    BuiltinSequence {
        sequence: "cs",
        action: SequenceAction::CreateSession,
        label: "create session",
        mutation: true,
    },
    BuiltinSequence {
        sequence: "dd",
        action: SequenceAction::Delete,
        label: "delete selected session/window/pane",
        mutation: true,
    },
    BuiltinSequence {
        sequence: "r",
        action: SequenceAction::Rename,
        label: "rename pane/window/session",
        mutation: true,
    },
    BuiltinSequence {
        sequence: "yy",
        action: SequenceAction::Copy,
        label: "copy selected item reference",
        mutation: false,
    },
];

pub(crate) fn available_sequences(
    management_enabled: bool,
) -> impl Iterator<Item = &'static BuiltinSequence> {
    BUILTIN_SEQUENCES
        .iter()
        .filter(move |binding| management_enabled || !binding.mutation)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SequenceDispatch {
    Builtin(SequenceAction),
    QuickLauncher(String),
}

#[derive(Clone, Debug)]
pub(crate) struct SequenceBinding {
    pub sequence: String,
    pub action: SequenceDispatch,
    pub label: String,
}

pub(crate) fn sequence_bindings(config: &crate::app_config::AppConfig) -> Vec<SequenceBinding> {
    let mut bindings: Vec<_> = available_sequences(config.tmux_management_enabled)
        .map(|binding| SequenceBinding {
            sequence: binding.sequence.into(),
            action: SequenceDispatch::Builtin(binding.action),
            label: binding.label.into(),
        })
        .collect();
    if config.tmux_management_enabled {
        bindings.extend(
            config
                .quick_launchers
                .iter()
                .filter(|launcher| launcher.enabled)
                .map(|launcher| SequenceBinding {
                    sequence: launcher.sequence.clone(),
                    action: SequenceDispatch::QuickLauncher(launcher.id.clone()),
                    label: launcher.label.clone(),
                }),
        );
    }
    bindings
}

#[derive(Default)]
pub(crate) struct KeySequence {
    pending: String,
    last: Option<Instant>,
    client: Option<String>,
}

pub(crate) enum SequenceResult {
    Pending,
    Match(SequenceDispatch, Option<String>),
    Miss,
}

impl KeySequence {
    pub(crate) fn push(
        &mut self,
        key: char,
        client: Option<String>,
        now: Instant,
        timeout: Duration,
        config: &crate::app_config::AppConfig,
    ) -> SequenceResult {
        if !self.pending.is_empty()
            && self.client.is_some()
            && client.is_some()
            && self.client != client
        {
            self.clear();
        }
        self.expire(now, timeout);
        self.pending.push(key);
        self.last = Some(now);
        if client.is_some() {
            self.client = client;
        }
        let bindings = sequence_bindings(config);
        if let Some(binding) = bindings
            .iter()
            .find(|binding| binding.sequence == self.pending)
        {
            let action = binding.action.clone();
            let client = self.client.take();
            self.clear();
            SequenceResult::Match(action, client)
        } else if bindings
            .iter()
            .any(|binding| binding.sequence.starts_with(&self.pending))
        {
            SequenceResult::Pending
        } else {
            self.clear();
            SequenceResult::Miss
        }
    }

    pub(crate) fn continuations(
        &self,
        config: &crate::app_config::AppConfig,
    ) -> Vec<(char, String)> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        sequence_bindings(config)
            .iter()
            .filter_map(|binding| {
                binding
                    .sequence
                    .strip_prefix(&self.pending)?
                    .chars()
                    .next()
                    .map(|key| (key, binding.label.clone()))
            })
            .collect()
    }

    pub(crate) fn deadline(&self, timeout: Duration) -> Option<Instant> {
        self.last.map(|last| last + timeout)
    }

    pub(crate) fn expire(&mut self, now: Instant, timeout: Duration) -> bool {
        let expired = self
            .last
            .is_some_and(|last| now.duration_since(last) >= timeout);
        if expired {
            self.clear();
        }
        expired
    }

    pub(crate) fn pending_prefix(&self) -> Option<char> {
        self.pending.chars().next()
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.last = None;
        self.client = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn config(management_enabled: bool) -> crate::app_config::AppConfig {
        let source = if management_enabled {
            ""
        } else {
            "[tmux_management]\nenabled = false"
        };
        let file = crate::app_config::parse(source).unwrap();
        crate::app_config::resolve(&file, &Default::default()).unwrap()
    }

    #[test]
    fn built_in_sequences_share_dispatch_continuations_and_expiry() {
        let start = Instant::now();
        let timeout = Duration::from_millis(1000);
        let mut sequence = KeySequence::default();
        let enabled = config(true);
        let disabled = config(false);

        assert!(matches!(
            sequence.push('c', Some("client-a".into()), start, timeout, &enabled),
            SequenceResult::Pending
        ));
        assert_eq!(
            sequence.continuations(&enabled),
            vec![
                ('c', "create window".into()),
                ('s', "create session".into())
            ]
        );
        assert!(matches!(
            sequence.push(
                'c',
                Some("client-a".into()),
                start + Duration::from_millis(10),
                timeout,
                &enabled
            ),
            SequenceResult::Match(
                SequenceDispatch::Builtin(SequenceAction::CreateWindow),
                Some(client)
            ) if client == "client-a"
        ));

        assert!(matches!(
            sequence.push('r', Some("client-a".into()), start, timeout, &enabled),
            SequenceResult::Match(
                SequenceDispatch::Builtin(SequenceAction::Rename),
                Some(client)
            ) if client == "client-a"
        ));
        assert!(matches!(
            sequence.push('r', None, start, timeout, &disabled),
            SequenceResult::Miss
        ));

        assert!(matches!(
            sequence.push('d', None, start, timeout, &disabled),
            SequenceResult::Miss
        ));
        assert!(matches!(
            sequence.push('g', None, start, timeout, &disabled),
            SequenceResult::Pending
        ));
        assert_eq!(
            sequence.continuations(&disabled),
            vec![('g', "first visible pane".into())]
        );
        assert!(sequence.expire(start + timeout + Duration::from_millis(1), timeout));
        assert!(sequence.continuations(&enabled).is_empty());
        assert!(matches!(
            sequence.push('g', None, start + timeout, timeout, &disabled),
            SequenceResult::Pending
        ));
    }

    #[test]
    fn copy_sequence_works_without_tmux_management() {
        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let mut sequence = KeySequence::default();
        let disabled = config(false);

        assert!(matches!(
            sequence.push('y', Some("client-a".into()), start, timeout, &disabled),
            SequenceResult::Pending
        ));
        assert!(matches!(
            sequence.push('y', Some("client-a".into()), start, timeout, &disabled),
            SequenceResult::Match(
                SequenceDispatch::Builtin(SequenceAction::Copy),
                Some(client)
            ) if client == "client-a"
        ));
    }

    #[test]
    fn sequence_continuations_do_not_cross_clients() {
        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let mut sequence = KeySequence::default();
        let enabled = config(true);

        assert!(matches!(
            sequence.push('c', Some("client-a".into()), start, timeout, &enabled),
            SequenceResult::Pending
        ));
        assert!(matches!(
            sequence.push('s', Some("client-b".into()), start, timeout, &enabled),
            SequenceResult::Miss
        ));
        assert!(matches!(
            sequence.push('c', Some("client-b".into()), start, timeout, &enabled),
            SequenceResult::Pending
        ));
        assert!(matches!(
            sequence.push('c', Some("client-b".into()), start, timeout, &enabled),
            SequenceResult::Match(
                SequenceDispatch::Builtin(SequenceAction::CreateWindow),
                Some(client)
            )
                if client == "client-b"
        ));
    }

    #[test]
    fn quick_launcher_sequences_dispatch_only_when_management_is_enabled() {
        let source = r#"
[tmux_management]
enabled = true

[quick_launchers.terminal]
sequence = "zt"
label = "terminal"
command = "fish"
"#;
        let file = crate::app_config::parse(source).unwrap();
        let enabled = crate::app_config::resolve(&file, &Default::default()).unwrap();
        let disabled = crate::app_config::resolve(
            &crate::app_config::parse(
                "[tmux_management]\nenabled=false\n[quick_launchers.terminal]\nsequence='zt'\nlabel='terminal'\ncommand='fish'",
            )
            .unwrap(),
            &Default::default(),
        )
        .unwrap();
        let start = Instant::now();
        let timeout = Duration::from_secs(1);
        let mut sequence = KeySequence::default();

        assert!(matches!(
            sequence.push('o', None, start, timeout, &enabled),
            SequenceResult::Pending
        ));
        assert_eq!(
            sequence.continuations(&enabled),
            vec![(('g'), "lazygit".into()), (('e'), "nvim".into())]
        );
        assert!(matches!(
            sequence.push('e', None, start, timeout, &enabled),
            SequenceResult::Match(
                SequenceDispatch::QuickLauncher(id),
                None
            ) if id == "nvim"
        ));
        assert!(matches!(
            sequence.push('o', None, start, timeout, &enabled),
            SequenceResult::Pending
        ));
        assert!(matches!(
            sequence.push('g', None, start, timeout, &enabled),
            SequenceResult::Match(
                SequenceDispatch::QuickLauncher(id),
                None
            ) if id == "lazygit"
        ));
        assert!(matches!(
            sequence.push('z', None, start, timeout, &enabled),
            SequenceResult::Pending
        ));
        assert_eq!(
            sequence.continuations(&enabled),
            vec![(('t'), "terminal".into())]
        );
        assert!(matches!(
            sequence.push('t', None, start, timeout, &enabled),
            SequenceResult::Match(
                SequenceDispatch::QuickLauncher(id),
                None
            ) if id == "terminal"
        ));
        assert!(matches!(
            sequence.push('o', None, start, timeout, &disabled),
            SequenceResult::Miss
        ));
        assert!(matches!(
            sequence.push('z', None, start, timeout, &disabled),
            SequenceResult::Miss
        ));
    }
}

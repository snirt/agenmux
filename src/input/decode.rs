//! Decode terminal bytes and daemon key packets into logical keys.
use super::terminal::{poll_fd, read_byte};
use super::{sequence_bindings, Key};
use crate::app_config::{action_for, Action, KeyChord, KeyMode, Keymap};
use std::time::Duration;

/// Physical byte(s) → chord. `next` yields escape-tail bytes, None once
/// nothing more arrives.
fn chord(first: u8, next: impl FnMut() -> Option<u8>) -> Option<KeyChord> {
    Some(match first {
        0x1b => {
            return match escape_input(next)? {
                EscapeInput::Chord(chord) => Some(chord),
                EscapeInput::Paste => None,
            }
        }
        0x09 => KeyChord::Tab,
        0x0a | 0x0d => KeyChord::Enter,
        0x08 | 0x7f => KeyChord::Backspace,
        0x00..=0x1f => KeyChord::Control(first),
        0x20..=0x7e => KeyChord::Printable(first),
        _ => return None,
    })
}

enum EscapeInput {
    Chord(KeyChord),
    Paste,
}

/// Consume the entire CSI/SS3 tail before deciding whether it is supported.
/// No tail is a bare Esc; an incomplete or unknown tail is nothing.
fn escape_input(mut next: impl FnMut() -> Option<u8>) -> Option<EscapeInput> {
    'escape: loop {
        let Some(prefix) = next() else {
            return Some(EscapeInput::Chord(KeyChord::Escape));
        };
        if prefix == 0x1b {
            continue;
        }
        if prefix != b'[' && prefix != b'O' {
            return None;
        }
        // Supported tails fit in four bytes; still drain longer unsupported tails.
        let mut tail = [0u8; 4];
        let mut len = 0usize;
        loop {
            let byte = next()?;
            // ESC starts a new sequence; CAN/SUB cancel the current sequence.
            match byte {
                0x1b => continue 'escape,
                0x18 | 0x1a => return None,
                _ => {}
            }
            if len < tail.len() {
                tail[len] = byte;
            }
            len += 1;
            if (0x40..=0x7e).contains(&byte) {
                break;
            }
        }
        let tail = tail.get(..len)?;
        return Some(EscapeInput::Chord(match tail {
            b"A" => KeyChord::Up,
            b"B" => KeyChord::Down,
            b"C" => KeyChord::Right,
            b"D" => KeyChord::Left,
            b"H" => KeyChord::Home,
            b"F" => KeyChord::End,
            b"200~" if prefix == b'[' => return Some(EscapeInput::Paste),
            [digit, b'~'] if prefix == b'[' => match digit {
                b'1' | b'7' => KeyChord::Home,
                b'3' => KeyChord::Delete,
                b'4' | b'8' => KeyChord::End,
                b'5' => KeyChord::PageUp,
                b'6' => KeyChord::PageDown,
                _ => return None,
            },
            _ => return None,
        }));
    }
}

/// Logical action → dispatcher key. Popup input maps chords through the
/// user's keymap; the daemon maps fixed FIFO protocol bytes through defaults.
fn action_key(keys: &Keymap, chord: KeyChord) -> Option<Key> {
    Some(match action_for(keys, chord)? {
        Action::Down => Key::Down,
        Action::Up => Key::Up,
        Action::Jump | Action::Accept => Key::Jump,
        Action::Search => Key::Search,
        Action::Filter => Key::ToggleAttention,
        Action::Reset | Action::Cancel => Key::AllStates,
        Action::Help => Key::Help,
        Action::Versions => Key::Versions,
        Action::Settings => Key::Settings,
        Action::Close => Key::Close,
        Action::Backspace => Key::Backspace,
        Action::Clear => Key::ClearSearch,
    })
}

/// Keys the daemon decodes with. Its FIFO carries the fixed `agenmux key`
/// protocol, not physical keys: the tmux tables already resolved the user's
/// chords into action names. The user's own keymap stays the one hints and
/// help are named from, so both modes advertise the keys that actually work.
pub(crate) fn protocol_keys(mode: KeyMode) -> &'static Keymap {
    static KEYS: std::sync::OnceLock<(Keymap, Keymap)> = std::sync::OnceLock::new();
    let (normal, search) = KEYS.get_or_init(|| {
        (
            crate::app_config::resolved_keys(KeyMode::Normal, None).unwrap(),
            crate::app_config::resolved_keys(KeyMode::Search, None).unwrap(),
        )
    });
    match mode {
        KeyMode::Normal => normal,
        KeyMode::Search => search,
    }
}

pub(crate) fn settings_keys() -> &'static Keymap {
    static KEYS: std::sync::OnceLock<Keymap> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = protocol_keys(KeyMode::Search).clone();
        if let Some(up) = keys.get_mut(&Action::Up) {
            up.push(KeyChord::Left);
        }
        if let Some(down) = keys.get_mut(&Action::Down) {
            down.push(KeyChord::Right);
        }
        keys
    })
}

fn decode_protocol_payload(
    first: u8,
    mut next: impl FnMut() -> Option<u8>,
    keys: &Keymap,
    config: &crate::app_config::AppConfig,
) -> Key {
    match first {
        0x01 => Key::WheelUp,
        0x02 => Key::WheelDown,
        0x0c => Key::AllStates,
        0x00 => next()
            .filter(|byte| (0x20..=0x7e).contains(byte))
            .map(|byte| Key::Text(char::from(byte).to_string()))
            .unwrap_or(Key::Other),
        _ => key_for_chord(first, chord(first, next), keys, config),
    }
}

fn key_for_chord(
    first: u8,
    chord: Option<KeyChord>,
    keys: &Keymap,
    config: &crate::app_config::AppConfig,
) -> Key {
    chord
        .and_then(|chord| {
            if keys.contains_key(&Action::Accept) {
                match chord {
                    KeyChord::Left => return Some(Key::Left),
                    KeyChord::Right => return Some(Key::Right),
                    KeyChord::Home => return Some(Key::Home),
                    KeyChord::End => return Some(Key::End),
                    KeyChord::Delete => return Some(Key::Delete),
                    _ => {}
                }
            }
            action_key(keys, chord)
        })
        .unwrap_or(match first {
            b'G' => Key::Last,
            b'.' => Key::TogglePanes,
            byte if sequence_bindings(config)
                .iter()
                .any(|binding| binding.sequence.as_bytes()[0] == byte) =>
            {
                Key::Sequence(char::from(byte), None)
            }
            // Fixed tree keys, like `G` and `.`: a configured chord wins.
            b' ' => Key::ToggleBranch,
            byte if byte == crate::app_config::fold_key(&config.normal) => Key::Left,
            b'z' => Key::CollapseAll,
            b'Z' => Key::ExpandAll,
            b'R' => Key::RestoreLayout,
            b'u' => Key::Undo,
            b'x' => Key::DismissLayout,
            b'v' => Key::Mark,
            b'V' => Key::MarkRange,
            0x03 | 0x04 => Key::Quit,
            0x1b if chord == Some(KeyChord::Left) => Key::Left,
            0x1b if chord == Some(KeyChord::Right) => Key::Right,
            _ => Key::Other,
        })
}

#[cfg(test)]
pub(crate) fn read_key(fd: libc::c_int, keys: &Keymap) -> Key {
    static DEFAULTS: std::sync::OnceLock<crate::app_config::AppConfig> = std::sync::OnceLock::new();
    let config = DEFAULTS.get_or_init(|| {
        crate::app_config::resolve(
            &crate::app_config::FileConfig::default(),
            &Default::default(),
        )
        .unwrap()
    });
    read_key_with_config(fd, keys, config)
}

pub(crate) fn read_key_with_config(
    fd: libc::c_int,
    keys: &Keymap,
    config: &crate::app_config::AppConfig,
) -> Key {
    let Some(b) = read_byte(fd) else {
        return Key::Quit;
    }; // EOF: explicit close
       // Every byte of the tail goes through the same polling reader. In mirror
       // mode keys arrive over a non-blocking FIFO that the key sender feeds one
       // byte at a time, so the tail is routinely still in flight; reading it
       // without polling hit EAGAIN and dropped every other arrow.
    let next = || {
        poll_fd(fd, Some(Duration::from_millis(50)))
            .then(|| read_byte(fd))
            .flatten()
    };
    match b {
        0x1b => {
            return match escape_input(next) {
                Some(EscapeInput::Paste) => read_paste(fd, false),
                Some(EscapeInput::Chord(chord)) => key_for_chord(b, Some(chord), keys, config),
                None => key_for_chord(b, None, keys, config),
            };
        }
        // Click target: a four-byte row index the mouse helper sends, as a
        // single (0x05) or double (0x0f) click.
        0x05 | 0x0f => {
            let mut index = [0u8; 4];
            for byte in &mut index {
                let Some(got) = next() else {
                    return Key::Other;
                };
                *byte = got;
            }
            let index = u32::from_be_bytes(index) as usize;
            return if b == 0x05 {
                Key::Select(index)
            } else {
                Key::Open(index)
            };
        }
        // Multi-key sequence, legacy packet without client identity.
        0x06 => {
            return next()
                .filter(|b| (0x20..=0x7e).contains(b))
                .map(|b| Key::Sequence(char::from(b), None))
                .unwrap_or(Key::Other)
        }
        // Framed sequence packet: key, u16 length, invoking client UTF-8.
        0x07 => {
            let Some(key) = next().filter(|b| (0x20..=0x7e).contains(b)) else {
                return Key::Other;
            };
            let (Some(high), Some(low)) = (next(), next()) else {
                return Key::Other;
            };
            let len = u16::from_be_bytes([high, low]) as usize;
            if len == 0 || len > 255 {
                return Key::Other;
            }
            let mut client = Vec::with_capacity(len);
            for _ in 0..len {
                let Some(byte) = next() else {
                    return Key::Other;
                };
                client.push(byte);
            }
            return String::from_utf8(client)
                .map(|client| Key::Sequence(char::from(key), Some(client)))
                .unwrap_or(Key::Other);
        }
        // Framed logical key: payload length, u16 client length, payload, client.
        0x08 => {
            let Some(payload_len) = next().map(usize::from).filter(|len| (1..=16).contains(len))
            else {
                return Key::Other;
            };
            let (Some(high), Some(low)) = (next(), next()) else {
                return Key::Other;
            };
            let client_len = u16::from_be_bytes([high, low]) as usize;
            if client_len == 0 || client_len > 255 {
                return Key::Other;
            }
            let mut payload = Vec::with_capacity(payload_len);
            for _ in 0..payload_len {
                let Some(byte) = next() else {
                    return Key::Other;
                };
                payload.push(byte);
            }
            let mut client = Vec::with_capacity(client_len);
            for _ in 0..client_len {
                let Some(byte) = next() else {
                    return Key::Other;
                };
                client.push(byte);
            }
            let mut payload = payload.into_iter();
            let key =
                decode_protocol_payload(payload.next().unwrap(), || payload.next(), keys, config);
            return String::from_utf8(client)
                .map(|client| Key::Owned(Box::new(key), client))
                .unwrap_or(Key::Other);
        }
        // Literal text from a split pane's PTY. Keep each packet <= PIPE_BUF
        // so it cannot interleave with a tmux key-table packet on the FIFO.
        0x09 => {
            let (Some(high), Some(low)) = (next(), next()) else {
                return Key::Other;
            };
            let len = u16::from_be_bytes([high, low]) as usize;
            if len == 0 || len > 480 {
                return Key::Other;
            }
            let mut bytes = Vec::with_capacity(len);
            for _ in 0..len {
                let Some(byte) = next() else {
                    return Key::Other;
                };
                bytes.push(byte);
            }
            return String::from_utf8(bytes)
                .map(Key::Text)
                .unwrap_or(Key::Other);
        }
        _ => {}
    }
    decode_protocol_payload(b, next, keys, config)
}

/// Consume a terminal's bracketed paste as one edit; never interpret pasted
/// Enter/Escape as commands. Drain oversized pastes before the next key.
fn read_paste(fd: libc::c_int, collect: bool) -> Key {
    let mut bytes = Vec::new();
    let mut tail = [0u8; 6];
    let mut count = 0usize;
    // A 1s idle gap ends draining; slower pastes need persistent state to stay isolated.
    while poll_fd(fd, Some(Duration::from_secs(1))) {
        let Some(byte) = read_byte(fd) else { break };
        tail[count % 6] = byte;
        count += 1;
        if count >= 6
            && (0..6)
                .map(|i| tail[(count + i) % 6])
                .eq(b"\x1b[201~".iter().copied())
        {
            bytes.truncate(count - 6);
            return if collect {
                Key::Text(String::from_utf8_lossy(&bytes).into_owned())
            } else {
                Key::Other
            };
        }
        if collect && bytes.len() < 65536 {
            bytes.push(byte);
        }
    }
    Key::Other
}

/// Popup/tty search owns printable input. Daemon search receives printable
/// bytes through NUL-prefixed packets decoded by read_key instead.
pub(crate) fn read_search_key(fd: libc::c_int, keys: &Keymap) -> Key {
    let Some(first) = read_byte(fd) else {
        return Key::Quit;
    };
    let next = || {
        poll_fd(fd, Some(Duration::from_millis(100)))
            .then(|| read_byte(fd))
            .flatten()
    };
    if first >= 0x20 && first != 0x7f {
        let len = if first < 0x80 {
            1
        } else if first & 0xe0 == 0xc0 {
            2
        } else if first & 0xf0 == 0xe0 {
            3
        } else if first & 0xf8 == 0xf0 {
            4
        } else {
            return Key::Other;
        };
        let mut bytes = vec![first];
        for _ in 1..len {
            let Some(b) = next() else {
                return Key::Other;
            };
            bytes.push(b);
        }
        return String::from_utf8(bytes)
            .map(Key::Text)
            .unwrap_or(Key::Other);
    }
    let chord = if first == 0x1b {
        match escape_input(next) {
            Some(EscapeInput::Paste) => return read_paste(fd, true),
            Some(EscapeInput::Chord(chord)) => Some(chord),
            None => None,
        }
    } else {
        chord(first, next)
    };
    chord
        .and_then(|chord| match chord {
            KeyChord::Left => Some(Key::Left),
            KeyChord::Right => Some(Key::Right),
            KeyChord::Home => Some(Key::Home),
            KeyChord::End => Some(Key::End),
            KeyChord::Delete => Some(Key::Delete),
            _ => action_key(keys, chord),
        })
        .unwrap_or(match first {
            0x03 | 0x04 => Key::Quit,
            _ => Key::Other,
        })
}

/// Typed input after a sequence prefix. tmux routes that key through its
/// sequence table; typed input has none, so a printable key goes to the
/// sequence instead of the keymap, where the `s` of `cs` opens settings.
pub(crate) fn read_sequence_key(fd: libc::c_int, keys: &Keymap) -> Key {
    match read_search_key(fd, keys) {
        Key::Text(text) if text.len() == 1 => Key::Sequence(char::from(text.as_bytes()[0]), None),
        key => key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::input::tests::config;

    #[test]
    fn arrows_work_in_both_cursor_key_modes() {
        // the regression: only CSI was decoded, so arrows did nothing in panes
        // tmux had put in application-cursor mode (it sends SS3 there)
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let feed = |b: &[u8]| unsafe { libc::write(fds[1], b.as_ptr().cast(), b.len()) };

        let keys = default_keys(crate::app_config::KeyMode::Normal);
        for seq in [b"\x1b[A".as_slice(), b"\x1bOA".as_slice()] {
            feed(seq);
            assert!(matches!(read_key(fds[0], &keys), Key::Up), "up: {seq:?}");
        }
        for seq in [b"\x1b[B".as_slice(), b"\x1bOB".as_slice()] {
            feed(seq);
            assert!(
                matches!(read_key(fds[0], &keys), Key::Down),
                "down: {seq:?}"
            );
        }
        feed(b"j");
        assert!(matches!(read_key(fds[0], &keys), Key::Down));
        feed(b"g");
        assert!(matches!(read_key(fds[0], &keys), Key::Sequence('g', None)));
        feed(&[0x06, b'g']);
        assert!(matches!(read_key(fds[0], &keys), Key::Sequence('g', None)));
        feed(&[0x07, b'c', 0, 7]);
        feed(b"client1");
        assert!(matches!(
            read_key(fds[0], &keys),
            Key::Sequence('c', Some(client)) if client == "client1"
        ));
        feed(b"G");
        assert!(matches!(read_key(fds[0], &keys), Key::Last));
        // Tree keys: Space toggles, h/Left collapse, Right expands, z/Z all.
        for (bytes, expected) in [
            (b" ".as_slice(), "toggle"),
            (b"h", "left"),
            (b"\x1b[D", "left"),
            (b"\x1b[C", "right"),
            (b"z", "collapse-all"),
            (b"Z", "expand-all"),
            (b"R", "restore-layout"),
            (b"u", "undo"),
            (b"x", "dismiss-layout"),
            (b"v", "mark"),
            (b"V", "mark-range"),
            (&[0x0b], "other"),
        ] {
            feed(bytes);
            let key = read_key(fds[0], &keys);
            assert!(
                matches!(
                    (&key, expected),
                    (Key::ToggleBranch, "toggle")
                        | (Key::Left, "left")
                        | (Key::Right, "right")
                        | (Key::CollapseAll, "collapse-all")
                        | (Key::ExpandAll, "expand-all")
                        | (Key::RestoreLayout, "restore-layout")
                        | (Key::Undo, "undo")
                        | (Key::DismissLayout, "dismiss-layout")
                        | (Key::Mark, "mark")
                        | (Key::MarkRange, "mark-range")
                        | (Key::Other, "other")
                ),
                "{bytes:?}: {key:?}"
            );
        }
        feed(&[0x01]);
        assert!(matches!(read_key(fds[0], &keys), Key::WheelUp));
        feed(&[0x02]);
        assert!(matches!(read_key(fds[0], &keys), Key::WheelDown));
        feed(b"U");
        assert!(matches!(read_key(fds[0], &keys), Key::Versions));
        feed(&[0, b'q']);
        assert!(matches!(read_key(fds[0], &keys), Key::Text(s) if s == "q"));
        feed(&[0x03]);
        assert!(matches!(read_key(fds[0], &keys), Key::Quit));

        // Remapped popup input: the user's chords decide, defaults are gone,
        // and search text/emergency keys stay outside the keymap.
        let file = crate::app_config::parse(
            "[keys.normal]\ndown = ['n', 'PageDown']\nup = ['p']\nclose = []\n[keys.search]\ncancel = ['C-g']\n",
        )
        .unwrap();
        let custom = crate::app_config::resolve(&file, &Default::default()).unwrap();
        feed(b"n");
        assert!(matches!(read_key(fds[0], &custom.normal), Key::Down));
        feed(b"\x1b[6~");
        assert!(matches!(read_key(fds[0], &custom.normal), Key::Down));
        feed(b"j");
        assert!(matches!(read_key(fds[0], &custom.normal), Key::Other));
        feed(b"q");
        assert!(matches!(read_key(fds[0], &custom.normal), Key::Other));
        feed(&[0x04]);
        assert!(matches!(read_key(fds[0], &custom.normal), Key::Quit));
        feed(&[0x07]);
        assert!(matches!(
            read_search_key(fds[0], &custom.search),
            Key::AllStates
        ));
        feed(&[0x03]);
        assert!(matches!(read_search_key(fds[0], &custom.search), Key::Quit));
        feed("é".as_bytes());
        assert!(matches!(read_search_key(fds[0], &custom.search), Key::Text(s) if s == "é"));
        feed(b"n");
        assert!(matches!(read_search_key(fds[0], &custom.search), Key::Text(s) if s == "n"));
        let enabled = config(true);
        let disabled = config(false);
        feed(b"o");
        assert!(matches!(
            read_key_with_config(fds[0], &enabled.normal, &enabled),
            Key::Sequence('o', None)
        ));
        feed(b"o");
        assert!(matches!(
            read_key_with_config(fds[0], &disabled.normal, &disabled),
            Key::Other
        ));
        // Beside a right-hand sidebar, l folds and h jumps.
        let right = crate::app_config::resolve(
            &crate::app_config::parse("[display]\nsidebar_position = 'right'").unwrap(),
            &Default::default(),
        )
        .unwrap();
        feed(b"l");
        assert!(matches!(
            read_key_with_config(fds[0], &right.normal, &right),
            Key::Left
        ));
        feed(b"h");
        assert!(matches!(
            read_key_with_config(fds[0], &right.normal, &right),
            Key::Jump
        ));
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    fn with_input(bytes: &[u8], check: impl FnOnce(libc::c_int)) {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let bytes = bytes.to_vec();
        let sender = std::thread::spawn(move || writer.write_all(&bytes).unwrap());
        check(reader.as_raw_fd());
        drop(reader);
        sender.join().unwrap();
    }

    #[test]
    fn typed_sequence_continuation_beats_the_keymap() {
        let config = config(true);
        with_input(b"s", |fd| {
            assert!(matches!(
                read_key_with_config(fd, &config.normal, &config),
                Key::Settings
            ));
        });
        with_input(b"s\x1b", |fd| {
            assert!(matches!(
                read_sequence_key(fd, &config.normal),
                Key::Sequence('s', None)
            ));
            assert!(!matches!(
                read_sequence_key(fd, &config.normal),
                Key::Sequence(..)
            ));
        });
    }

    #[test]
    fn normal_paste_does_not_dispatch_commands() {
        let config = config(true);
        for body in [
            b"xuR\rdd\x03\x04".as_slice(),
            b"",
            b"\x1b[20x\x1b[201x\x1b[A",
        ] {
            let mut bytes = b"\x1b[200~".to_vec();
            bytes.extend_from_slice(body);
            bytes.extend_from_slice(b"\x1b[201~j");
            with_input(&bytes, |fd| {
                assert!(matches!(
                    read_key_with_config(fd, &config.normal, &config),
                    Key::Other
                ));
                assert!(matches!(read_key(fd, &config.normal), Key::Down));
                assert!(matches!(read_key(fd, &config.normal), Key::Quit));
            });
        }
    }

    #[test]
    fn unknown_escape_sequences_do_not_leak_into_either_input_mode() {
        let normal = default_keys(KeyMode::Normal);
        let search = default_keys(KeyMode::Search);
        for sequence in [
            b"\x1b[1;5A".as_slice(),
            b"\x1b[1;2B",
            b"\x1b[1;3C",
            b"\x1b[15;2~",
            b"\x1b[200;1~",
            b"\x1b[1 q",
            b"\x1b[?25h",
            b"\x1b[Z",
        ] {
            let mut bytes = sequence.to_vec();
            bytes.push(b'j');
            with_input(&bytes, |fd| {
                assert!(matches!(read_key(fd, &normal), Key::Other), "{sequence:?}");
                assert!(matches!(read_key(fd, &normal), Key::Down), "{sequence:?}");
                assert!(matches!(read_key(fd, &normal), Key::Quit), "{sequence:?}");
            });
            with_input(&bytes, |fd| {
                assert!(
                    matches!(read_search_key(fd, &search), Key::Other),
                    "{sequence:?}"
                );
                assert!(
                    matches!(read_search_key(fd, &search), Key::Text(text) if text == "j"),
                    "{sequence:?}"
                );
                assert!(
                    matches!(read_search_key(fd, &search), Key::Quit),
                    "{sequence:?}"
                );
            });
        }
    }

    #[test]
    fn interrupted_escape_restarts_without_leaking_bytes() {
        let normal = default_keys(KeyMode::Normal);
        let search = default_keys(KeyMode::Search);
        for bytes in [
            b"\x1b[1;\x1b[Aj".as_slice(),
            b"\x1bO1;\x1bOAj",
            b"\x1b[1;\x1b\x1b[Aj",
            b"\x1b\x1b[Aj",
        ] {
            with_input(bytes, |fd| {
                assert!(matches!(read_key(fd, &normal), Key::Up));
                assert!(matches!(read_key(fd, &normal), Key::Down));
                assert!(matches!(read_key(fd, &normal), Key::Quit));
            });
            with_input(bytes, |fd| {
                assert!(matches!(read_search_key(fd, &search), Key::Up));
                assert!(matches!(read_search_key(fd, &search), Key::Text(text) if text == "j"));
                assert!(matches!(read_search_key(fd, &search), Key::Quit));
            });
        }
        for bytes in [b"\x1b[1;\x1b[Rj".as_slice(), b"\x1b[1;\x1b[1;5Aj"] {
            with_input(bytes, |fd| {
                assert!(matches!(read_key(fd, &normal), Key::Other));
                assert!(matches!(read_key(fd, &normal), Key::Down));
                assert!(matches!(read_key(fd, &normal), Key::Quit));
            });
            with_input(bytes, |fd| {
                assert!(matches!(read_search_key(fd, &search), Key::Other));
                assert!(matches!(read_search_key(fd, &search), Key::Text(text) if text == "j"));
                assert!(matches!(read_search_key(fd, &search), Key::Quit));
            });
        }
        let paste = b"\x1b[1;\x1b[200~xuR\rdd\x18\x1a\x1b[201~j";
        with_input(paste, |fd| {
            assert!(matches!(read_key(fd, &normal), Key::Other));
            assert!(matches!(read_key(fd, &normal), Key::Down));
            assert!(matches!(read_key(fd, &normal), Key::Quit));
        });
        with_input(paste, |fd| {
            assert!(
                matches!(read_search_key(fd, &search), Key::Text(text) if text == "xuR\rdd\x18\x1a")
            );
            assert!(matches!(read_search_key(fd, &search), Key::Text(text) if text == "j"));
            assert!(matches!(read_search_key(fd, &search), Key::Quit));
        });
    }

    #[test]
    fn cancelled_escape_preserves_the_next_key() {
        let normal = default_keys(KeyMode::Normal);
        let search = default_keys(KeyMode::Search);
        for bytes in [
            b"\x1b[1;\x18j".as_slice(),
            b"\x1b[1;\x1aj",
            b"\x1bO1;\x18j",
            b"\x1bO1;\x1aj",
        ] {
            with_input(bytes, |fd| {
                assert!(matches!(read_key(fd, &normal), Key::Other));
                assert!(matches!(read_key(fd, &normal), Key::Down));
                assert!(matches!(read_key(fd, &normal), Key::Quit));
            });
            with_input(bytes, |fd| {
                assert!(matches!(read_search_key(fd, &search), Key::Other));
                assert!(matches!(read_search_key(fd, &search), Key::Text(text) if text == "j"));
                assert!(matches!(read_search_key(fd, &search), Key::Quit));
            });
        }
    }

    #[test]
    fn oversized_paste_is_drained_in_both_modes() {
        let normal = default_keys(KeyMode::Normal);
        let search = default_keys(KeyMode::Search);
        for len in [65530, 65531, 65535, 65536, 65537, 70000] {
            let mut bytes = b"\x1b[200~".to_vec();
            bytes.extend(std::iter::repeat_n(b'x', len));
            bytes.extend_from_slice(b"\x1b[201~j");
            with_input(&bytes, |fd| {
                assert!(matches!(read_key(fd, &normal), Key::Other));
                assert!(matches!(read_key(fd, &normal), Key::Down));
                assert!(matches!(read_key(fd, &normal), Key::Quit));
            });
            with_input(&bytes, |fd| {
                assert!(
                    matches!(
                        read_search_key(fd, &search),
                        Key::Text(text) if text == "x".repeat(len.min(65536))
                    ),
                    "length: {len}"
                );
                assert!(matches!(read_search_key(fd, &search), Key::Text(text) if text == "j"));
                assert!(matches!(read_search_key(fd, &search), Key::Quit));
            });
        }
    }

    #[test]
    fn escape_parsing_stays_inside_logical_key_packets() {
        let normal = default_keys(KeyMode::Normal);
        for payload in [
            b"\x1b[200~".as_slice(),
            b"\x1b[1;5A",
            b"\x1b[1;",
            b"\x1b[1;\x1b[R",
            b"\x1b[1;\x18",
            b"\x1b[1;\x1a",
        ] {
            let mut bytes = vec![0x08, payload.len() as u8, 0, 7];
            bytes.extend_from_slice(payload);
            bytes.extend_from_slice(b"client1\x08\x01\x00\x07jclient1");
            with_input(&bytes, |fd| {
                assert!(matches!(
                    read_key(fd, &normal),
                    Key::Owned(key, client) if matches!(*key, Key::Other) && client == "client1"
                ));
                assert!(matches!(
                    read_key(fd, &normal),
                    Key::Owned(key, client) if matches!(*key, Key::Down) && client == "client1"
                ));
                assert!(matches!(read_key(fd, &normal), Key::Quit));
            });
        }
    }

    #[test]
    fn incomplete_input_ends_without_an_action() {
        let normal = default_keys(KeyMode::Normal);
        let search = default_keys(KeyMode::Search);
        for bytes in [b"\x1b[".as_slice(), b"\x1b[1;", b"\x1b[200~xuR\rdd"] {
            with_input(bytes, |fd| {
                assert!(matches!(read_key(fd, &normal), Key::Other));
                assert!(matches!(read_key(fd, &normal), Key::Quit));
            });
            with_input(bytes, |fd| {
                assert!(matches!(read_search_key(fd, &search), Key::Other));
                assert!(matches!(read_search_key(fd, &search), Key::Quit));
            });
        }
    }

    #[test]
    fn incomplete_input_times_out_and_next_key_still_works() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        for text_mode in [false, true] {
            let keys = default_keys(if text_mode {
                KeyMode::Search
            } else {
                KeyMode::Normal
            });
            for bytes in [b"\x1b[".as_slice(), b"\x1b[1;", b"\x1b[200~xuR\rdd"] {
                let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
                let read = || {
                    if text_mode {
                        read_search_key(reader.as_raw_fd(), &keys)
                    } else {
                        read_key(reader.as_raw_fd(), &keys)
                    }
                };
                writer.write_all(bytes).unwrap();
                assert!(matches!(read(), Key::Other));
                writer.write_all(b"j").unwrap();
                if text_mode {
                    assert!(matches!(read(), Key::Text(text) if text == "j"));
                } else {
                    assert!(matches!(read(), Key::Down));
                }
            }
        }
    }

    #[test]
    fn long_unknown_csi_is_drained_without_growing_the_capture() {
        let normal = default_keys(KeyMode::Normal);
        let mut bytes = b"\x1b[".to_vec();
        bytes.extend(std::iter::repeat_n(b'1', 10000));
        bytes.extend_from_slice(b"Aj");
        with_input(&bytes, |fd| {
            assert!(matches!(read_key(fd, &normal), Key::Other));
            assert!(matches!(read_key(fd, &normal), Key::Down));
            assert!(matches!(read_key(fd, &normal), Key::Quit));
        });
    }

    #[test]
    fn chunked_escape_and_paste_wait_for_in_flight_bytes() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        for text_mode in [false, true] {
            let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
            let fd = reader.as_raw_fd();
            // Each byte goes out once the reader has taken the previous one,
            // so the parser waits on bytes still in flight. A fixed sleep per
            // byte could outlast its timeouts on a slow runner.
            let unread = move || {
                let mut n: libc::c_int = 0;
                assert_eq!(unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) }, 0);
                n
            };
            let sender = std::thread::spawn(move || {
                let mut send = |bytes: &[u8]| {
                    for byte in bytes {
                        while unread() > 0 {
                            std::thread::yield_now();
                        }
                        writer.write_all(&[*byte]).unwrap();
                    }
                };
                send(b"\x1b[1;5A\x1b[200~");
                // Inside a paste, well within its 1s idle limit.
                std::thread::sleep(Duration::from_millis(150));
                send("xuR\rddé\x1b[201~j".as_bytes());
            });
            let keys = default_keys(if text_mode {
                KeyMode::Search
            } else {
                KeyMode::Normal
            });
            let read = || {
                if text_mode {
                    read_search_key(fd, &keys)
                } else {
                    read_key(fd, &keys)
                }
            };
            assert!(matches!(read(), Key::Other));
            let paste = read();
            if text_mode {
                assert!(matches!(paste, Key::Text(text) if text == "xuR\rddé"));
                assert!(matches!(read(), Key::Text(text) if text == "j"));
            } else {
                assert!(matches!(paste, Key::Other));
                assert!(matches!(read(), Key::Down));
            }
            assert!(matches!(read(), Key::Quit));
            sender.join().unwrap();
        }
    }

    #[test]
    fn popup_text_keys_and_bracketed_paste_are_atomic() {
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let keys = default_keys(crate::app_config::KeyMode::Search);
        let feed = |bytes: &[u8]| {
            assert_eq!(
                unsafe { libc::write(fds[1], bytes.as_ptr().cast(), bytes.len()) },
                bytes.len() as isize
            )
        };
        for (bytes, expected) in [
            (b"\x1b[D".as_slice(), "left"),
            (b"\x1bOC", "right"),
            (b"\x1b[H", "home"),
            (b"\x1b[4~", "end"),
            (b"\x1b[3~", "delete"),
        ] {
            feed(bytes);
            let key = read_search_key(fds[0], &keys);
            assert!(matches!(
                (key, expected),
                (Key::Left, "left")
                    | (Key::Right, "right")
                    | (Key::Home, "home")
                    | (Key::End, "end")
                    | (Key::Delete, "delete")
            ));
        }
        feed(b"\x1b[200~hello\n\x1b[A\xc3\xa9\x1b[201~x");
        assert!(
            matches!(read_search_key(fds[0], &keys), Key::Text(text) if text == "hello\n\x1b[Aé")
        );
        assert!(matches!(read_search_key(fds[0], &keys), Key::Text(text) if text == "x"));
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    /// Feed escape_input a scripted tail. Every byte goes through the same
    /// reader, which is the point: mirror mode delivers keys over a
    /// non-blocking FIFO one byte at a time, so a tail byte that has not
    /// arrived yet must be waited for, not read blind. Reading the pair
    /// without polling hit EAGAIN and dropped every other arrow.
    fn decode(tail: &[Option<u8>]) -> Option<KeyChord> {
        let mut it = tail.iter().copied();
        chord(0x1b, move || it.next().flatten())
    }

    fn default_keys(mode: crate::app_config::KeyMode) -> Keymap {
        crate::app_config::resolved_keys(mode, None).unwrap()
    }

    #[test]
    fn escape_tails_decode_in_both_cursor_key_modes() {
        assert_eq!(decode(&[Some(b'['), Some(b'A')]), Some(KeyChord::Up));
        assert_eq!(decode(&[Some(b'['), Some(b'B')]), Some(KeyChord::Down));
        assert_eq!(decode(&[Some(b'O'), Some(b'A')]), Some(KeyChord::Up));
        assert_eq!(decode(&[Some(b'O'), Some(b'B')]), Some(KeyChord::Down));
        assert_eq!(decode(&[Some(b'['), Some(b'H')]), Some(KeyChord::Home));
        assert_eq!(
            decode(&[Some(b'['), Some(b'1'), Some(b'~')]),
            Some(KeyChord::Home)
        );
        assert_eq!(
            decode(&[Some(b'['), Some(b'5'), Some(b'~')]),
            Some(KeyChord::PageUp)
        );
        assert_eq!(decode(&[]), Some(KeyChord::Escape));
        assert_eq!(decode(&[None]), Some(KeyChord::Escape));
        // a tail that never completes is not a close — Esc already decided that
        assert_eq!(decode(&[Some(b'['), None]), None);
        assert_eq!(decode(&[Some(b'['), Some(b'Z')]), None);
        assert_eq!(decode(&[Some(b'['), Some(b'5'), None]), None);
        // bare Esc is the normal reset and the search cancel by default
        let normal = default_keys(crate::app_config::KeyMode::Normal);
        let search = default_keys(crate::app_config::KeyMode::Search);
        assert!(matches!(
            action_key(&normal, KeyChord::Escape),
            Some(Key::AllStates)
        ));
        assert!(matches!(
            action_key(&search, KeyChord::Escape),
            Some(Key::AllStates)
        ));
        assert!(matches!(
            action_key(&search, KeyChord::Control(21)),
            Some(Key::ClearSearch)
        ));
        assert!(action_key(&normal, KeyChord::Control(21)).is_none());
        assert!(matches!(
            action_key(settings_keys(), KeyChord::Left),
            Some(Key::Up)
        ));
        assert!(matches!(
            action_key(settings_keys(), KeyChord::Right),
            Some(Key::Down)
        ));
    }

    #[test]
    fn click_packets_decode_single_and_double_clicks() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe { libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK) };
        let packets = [0x05u8, 0, 0, 1, 2, 0x0f, 0, 0, 0, 7];
        unsafe { libc::write(fds[1], packets.as_ptr().cast(), packets.len()) };
        let keys = default_keys(crate::app_config::KeyMode::Normal);
        assert!(matches!(read_key(fds[0], &keys), Key::Select(258)));
        assert!(matches!(read_key(fds[0], &keys), Key::Open(7)));
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    #[test]
    fn bare_esc_clears_filters() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe { libc::fcntl(fds[0], libc::F_SETFL, libc::O_NONBLOCK) };
        unsafe { libc::write(fds[1], [0x1bu8].as_ptr().cast(), 1) };
        assert!(matches!(
            read_key(fds[0], &default_keys(crate::app_config::KeyMode::Normal)),
            Key::AllStates
        ));
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}

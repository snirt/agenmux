//! Nonblocking writes to the daemon's key FIFO, shared by terminal and adapter senders.

/// Relay terminal paste to the daemon without interpreting its bytes as keys.
pub(crate) fn send_text_to(runtime: &std::path::Path, text: &str) -> i32 {
    let mut limit = text.len().min(2048);
    while !text.is_char_boundary(limit) {
        limit -= 1;
    }
    let mut remaining = &text[..limit];
    while !remaining.is_empty() {
        let mut end = remaining.len().min(480);
        while !remaining.is_char_boundary(end) {
            end -= 1;
        }
        let (chunk, rest) = remaining.split_at(end);
        let mut packet = vec![0x09, (chunk.len() >> 8) as u8, chunk.len() as u8];
        packet.extend_from_slice(chunk.as_bytes());
        if send_bytes_to(runtime, &packet) != 0 {
            return 1;
        }
        remaining = rest;
    }
    0
}

pub(crate) fn send_bytes_to(runtime: &std::path::Path, bytes: &[u8]) -> i32 {
    write_fifo(runtime, bytes).is_err() as i32
}

pub(crate) fn write_fifo(runtime: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let path = runtime.join("agenmux-keys");
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let wrote = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
    let error = std::io::Error::last_os_error();
    unsafe { libc::close(fd) };
    if wrote != bytes.len() as isize {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::input::{decode::read_key, protocol_keys, Key};

    #[test]
    fn split_text_packets_preserve_unicode_across_fifo_chunks() {
        let runtime =
            std::env::temp_dir().join(format!("agenmux-paste-test-{}", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        let path = runtime.join("agenmux-keys");
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
        assert!(fd >= 0);
        let text = "é".repeat(245);
        assert_eq!(send_text_to(&runtime, &text), 0);
        let keys = protocol_keys(crate::app_config::KeyMode::Search);
        let mut received = String::new();
        for _ in 0..2 {
            match read_key(fd, keys) {
                Key::Text(chunk) => received.push_str(&chunk),
                key => panic!("unexpected paste packet: {key:?}"),
            }
        }
        assert_eq!(received, text);
        unsafe { libc::close(fd) };
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(runtime).unwrap();
    }
}

// Exercise each screen through the public detector. The directory names the
// agent; the screen is <state>[-n].txt with an optional .title sidecar.
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn fixtures_match_expected_state() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bin = env!("CARGO_BIN_EXE_agenmux");
    let mut checked = 0;
    for entry in fs::read_dir(root.join("tests/fixtures")).unwrap() {
        let dir = entry.unwrap().path();
        let agent = dir.file_name().unwrap().to_str().unwrap();
        if agent == "sidebar" || agent.starts_with('.') {
            continue;
        }
        let conf = root.join(format!("agents/{agent}.conf"));
        assert!(conf.is_file(), "missing configuration for {agent}");
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let fixture = path.file_stem().unwrap().to_str().unwrap();
            if fixture.starts_with('.') {
                continue;
            }
            if path.extension().is_some_and(|ext| ext == "title") {
                assert!(path.with_extension("txt").is_file(), "orphaned {path:?}");
                continue;
            }
            assert!(path.extension().is_some_and(|ext| ext == "txt"), "{path:?}");
            let expected = match fixture.split_once('-') {
                Some((state, variant)) if variant.parse::<u32>().is_ok() => state,
                _ => fixture,
            };
            let title = match fs::read_to_string(path.with_extension("title")) {
                Ok(title) => title,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(err) => panic!("{path:?}: {err}"),
            };
            let out = Command::new(bin)
                .arg("detect")
                .arg(&conf)
                .arg(&path)
                .arg(title.trim_end())
                .output()
                .unwrap();
            assert!(out.status.success(), "detect failed for {agent}/{fixture}");
            let got = String::from_utf8_lossy(&out.stdout);
            assert_eq!(got.trim(), expected, "fixture {agent}/{fixture}");
            checked += 1;
        }
    }
    assert!(checked >= 32, "only {checked} fixtures found");
}

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_REPO: &str = "https://github.com/snirt/agenmux";
pub(crate) const CURRENT_TAG: &str = concat!("v", env!("CARGO_PKG_VERSION"));

pub(crate) fn repo() -> String {
    crate::compat_env("AGENMUX_REPO", "AGENTS_MON_REPO").unwrap_or_else(|| DEFAULT_REPO.to_string())
}

pub(crate) fn release_dir(plugin_dir: &Path) -> PathBuf {
    plugin_dir.join("target/release")
}

pub(crate) fn runtime_name(plugin_dir: &Path) -> &'static str {
    if plugin_dir.join("agenmux.tmux").is_file() {
        "agenmux"
    } else {
        "agents-mon"
    }
}

pub(crate) fn engine_path(plugin_dir: &Path) -> PathBuf {
    release_dir(plugin_dir).join(runtime_name(plugin_dir))
}

pub(crate) fn state_path(plugin_dir: &Path) -> PathBuf {
    release_dir(plugin_dir).join(format!(".{}-version", runtime_name(plugin_dir)))
}

pub(crate) fn package_engine(package: &Path) -> PathBuf {
    let canonical = package.join("target/release/agenmux");
    if canonical.is_file() {
        canonical
    } else {
        package.join("target/release/agents-mon")
    }
}

fn latest_file(plugin_dir: &Path) -> PathBuf {
    release_dir(plugin_dir).join(".agenmux-latest")
}

fn tags_file(plugin_dir: &Path) -> PathBuf {
    release_dir(plugin_dir).join(".agenmux-tags")
}

fn legacy_latest_file(plugin_dir: &Path) -> PathBuf {
    release_dir(plugin_dir).join(".agents-mon-latest")
}

fn legacy_tags_file(plugin_dir: &Path) -> PathBuf {
    release_dir(plugin_dir).join(".agents-mon-tags")
}

// Startup and the picker only read local state. Only an explicit update or
// refresh may fall back to the network.
fn cached_latest(plugin_dir: &Path) -> Option<String> {
    first_line(&latest_file(plugin_dir))
        .or_else(|| first_line(&legacy_latest_file(plugin_dir)))
        .filter(|tag| valid_tag(tag))
}

pub(crate) fn update_available(plugin_dir: &Path, current: &str) -> Option<String> {
    cached_latest(plugin_dir).filter(|tag| compare_tags(tag, current).is_gt())
}

pub(crate) fn cached_tags(plugin_dir: &Path) -> Vec<String> {
    let raw = fs::read_to_string(tags_file(plugin_dir))
        .or_else(|_| fs::read_to_string(legacy_tags_file(plugin_dir)))
        .unwrap_or_default();
    sorted_tags(raw.lines().map(str::trim))
}

fn run(program: impl AsRef<OsStr>, args: &[&str]) -> std::io::Result<Output> {
    Command::new(program).args(args).output()
}

fn success(program: impl AsRef<OsStr>, args: &[&str]) -> bool {
    run(program, args).is_ok_and(|output| output.status.success())
}

pub(crate) fn atomic_write(path: &Path, value: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staged = path.with_extension(format!("tmp-{}-{stamp}", std::process::id()));
    fs::write(&staged, value)?;
    fs::rename(staged, path)
}

pub(crate) fn latest_remote_tag(repo: &str) -> Option<String> {
    let output = run(
        "curl",
        &[
            "-fsSL",
            "--max-time",
            "20",
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
            &format!("{repo}/releases/latest"),
        ],
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8(output.stdout).ok()?;
    let tag = url.trim_end_matches('/').rsplit('/').next()?;
    valid_tag(tag).then(|| tag.to_string())
}

fn numeric_parts(tag: &str) -> Vec<u64> {
    tag.trim_start_matches('v')
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

fn natural_cmp(left: &str, right: &str) -> Ordering {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    let (mut l, mut r) = (0, 0);
    while l < left.len() && r < right.len() {
        if left[l].is_ascii_digit() && right[r].is_ascii_digit() {
            let (l0, r0) = (l, r);
            while l < left.len() && left[l].is_ascii_digit() {
                l += 1;
            }
            while r < right.len() && right[r].is_ascii_digit() {
                r += 1;
            }
            let ld = &left[l0..l];
            let rd = &right[r0..r];
            let ld = &ld[ld.iter().position(|b| *b != b'0').unwrap_or(ld.len())..];
            let rd = &rd[rd.iter().position(|b| *b != b'0').unwrap_or(rd.len())..];
            match ld.len().cmp(&rd.len()).then_with(|| ld.cmp(rd)) {
                Ordering::Equal => {}
                order => return order,
            }
        } else {
            match left[l].cmp(&right[r]) {
                Ordering::Equal => {
                    l += 1;
                    r += 1;
                }
                order => return order,
            }
        }
    }
    (left.len() - l).cmp(&(right.len() - r))
}

pub(crate) fn compare_tags(left: &str, right: &str) -> Ordering {
    let (left_version, left_pre) = left
        .split_once('-')
        .map_or((left, None), |(v, p)| (v, Some(p)));
    let (right_version, right_pre) = right
        .split_once('-')
        .map_or((right, None), |(v, p)| (v, Some(p)));
    let (left_parts, right_parts) = (numeric_parts(left_version), numeric_parts(right_version));
    for i in 0..left_parts.len().max(right_parts.len()) {
        match left_parts
            .get(i)
            .copied()
            .unwrap_or(0)
            .cmp(&right_parts.get(i).copied().unwrap_or(0))
        {
            Ordering::Equal => {}
            order => return order,
        }
    }
    match (left_pre, right_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left), Some(right)) => natural_cmp(left, right),
    }
}

fn sorted_tags<'a>(candidates: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut tags: Vec<_> = candidates
        .filter(|tag| valid_tag(tag))
        .map(str::to_owned)
        .collect();
    tags.sort_by(|left, right| compare_tags(right, left).then_with(|| right.cmp(left)));
    tags
}

fn remote_tags(repo: &str, latest: &str) -> Vec<String> {
    let Ok(output) = Command::new("git")
        .args(["ls-remote", "--tags", "--refs", repo])
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1000")
        .env("GIT_HTTP_LOW_SPEED_TIME", "20")
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut tags = sorted_tags(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_whitespace().nth(1))
            .filter_map(|reference| reference.strip_prefix("refs/tags/")),
    );
    tags.iter()
        .position(|tag| tag == latest)
        .map_or_else(Vec::new, |start| tags.split_off(start))
}

/// Refresh the release notice and picker files. Network failures are best effort
/// and never interrupt the sidebar.
pub fn refresh(plugin_dir: &Path) -> i32 {
    let repository = repo();
    let Some(latest) = latest_remote_tag(&repository) else {
        return 0;
    };
    if atomic_write(&latest_file(plugin_dir), &format!("{latest}\n")).is_err() {
        return 0;
    }
    let tags = remote_tags(&repository, &latest);
    if !tags.is_empty() {
        let _ = atomic_write(&tags_file(plugin_dir), &format!("{}\n", tags.join("\n")));
    }
    0
}

pub(crate) fn valid_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

pub(crate) fn manifest_tag(plugin_dir: &Path) -> Option<String> {
    fs::read_to_string(plugin_dir.join("Cargo.toml"))
        .ok()?
        .lines()
        .find_map(|line| {
            let line = line.trim();
            let version = line
                .strip_prefix("version")?
                .trim_start()
                .strip_prefix('=')?
                .trim();
            let version = version.strip_prefix('"')?.strip_suffix('"')?;
            Some(format!("v{version}"))
        })
}

fn fail(message: &str) -> i32 {
    crate::mux::note(message);
    1
}

pub(crate) fn first_line(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()?
        .lines()
        .next()
        .map(str::to_string)
}

fn resolve_target(plugin_dir: &Path, requested: &str) -> Option<String> {
    if requested != "latest" {
        return valid_tag(requested).then(|| requested.to_string());
    }
    cached_latest(plugin_dir).or_else(|| latest_remote_tag(&repo()))
}

pub(crate) fn git_output(plugin_dir: &Path, args: &[&str]) -> Option<Output> {
    Command::new("git")
        .arg("-C")
        .arg(plugin_dir)
        .args(args)
        .output()
        .ok()
}

fn git_success(plugin_dir: &Path, args: &[&str]) -> bool {
    git_output(plugin_dir, args).is_some_and(|output| output.status.success())
}

/// The ref a failed switch returns to. Refuses dirty or unreadable trees.
pub(crate) fn git_previous(plugin_dir: &Path) -> Result<String, &'static str> {
    let status = git_output(plugin_dir, &["status", "--porcelain"]).ok_or("status")?;
    if !status.status.success() {
        return Err("status");
    }
    if !status.stdout.is_empty() {
        return Err("dirty");
    }
    let symbolic =
        git_output(plugin_dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok_or("status")?;
    let previous = if symbolic.status.success() {
        String::from_utf8_lossy(&symbolic.stdout).trim().to_string()
    } else if symbolic.status.code() == Some(1) {
        git_output(plugin_dir, &["rev-parse", "HEAD"])
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_default()
    } else {
        return Err("status");
    };
    if previous.is_empty() {
        return Err("status");
    }
    Ok(previous)
}

/// The commit a local release tag points at.
pub(crate) fn git_tag_commit(plugin_dir: &Path, tag: &str) -> Option<String> {
    git_output(
        plugin_dir,
        &[
            "rev-parse",
            "-q",
            "--verify",
            &format!("refs/tags/{tag}^{{commit}}"),
        ],
    )
    .filter(|output| output.status.success())
    .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    .filter(|commit| !commit.is_empty())
}

/// Offline: move HEAD to a release tag that is already present locally.
pub(crate) fn git_checkout_tag(plugin_dir: &Path, target: &str) -> Result<(), &'static str> {
    git_tag_commit(plugin_dir, target).ok_or("unknown")?;
    git_success(plugin_dir, &["checkout", "--quiet", target])
        .then_some(())
        .ok_or("checkout")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(prefix: &str) -> std::io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}.{}.{stamp}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn update_sibling(plugin_dir: &Path, label: &str) -> std::io::Result<PathBuf> {
    let parent = plugin_dir
        .parent()
        .ok_or_else(|| std::io::Error::other("plugin directory has no parent"))?;
    let mut name = plugin_dir
        .file_name()
        .unwrap_or_else(|| OsStr::new("plugin"))
        .to_os_string();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    name.push(format!(".{label}-{}-{stamp}", std::process::id()));
    Ok(parent.join(name))
}

fn expected_version(tag: &str) -> &str {
    tag.strip_prefix('v').unwrap_or(tag)
}

pub(crate) fn engine_matches(binary: &Path, target: &str) -> bool {
    Command::new(binary)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| {
            let actual = String::from_utf8_lossy(&output.stdout);
            let version = expected_version(target);
            matches!(
                actual.trim(),
                value if value == format!("agenmux {version}")
                    || value == format!("agents-mon {version}")
            )
        })
}

/// Download and verify release `target` into `dest` with this tree's
/// installer, then check the packaged engine reports that exact version.
pub(crate) fn fetch_package(
    plugin_dir: &Path,
    target: &str,
    dest: &Path,
) -> Result<PathBuf, &'static str> {
    let output = Command::new("bash")
        .arg(plugin_dir.join("scripts/install-bin.sh"))
        .arg("fetch")
        .arg(target)
        .arg(dest)
        .output()
        .map_err(|_| "fetch")?;
    if !output.status.success() {
        return Err("fetch");
    }
    let package = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let binary = package_engine(&package);
    if !package.is_dir() || !engine_matches(&binary, target) {
        return Err("engine");
    }
    Ok(package)
}

pub(crate) fn write_engine_state(plugin_dir: &Path, target: &str) -> std::io::Result<()> {
    let revision = git_output(plugin_dir, &["rev-parse", "HEAD"])
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|revision| !revision.is_empty())
        .unwrap_or_else(|| "-".to_string());
    atomic_write(&state_path(plugin_dir), &format!("{target}\n{revision}\n"))
}

fn restore_snapshot(path: &Path, snapshot: &Path, existed: bool) -> std::io::Result<()> {
    if !existed {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
    }
    let staged = path.with_extension(format!("restore-{}", std::process::id()));
    fs::copy(snapshot, &staged)?;
    fs::rename(staged, path)
}

fn replace_engine_and_state(
    destination: &Path,
    staged: &Path,
    state: &Path,
    backup_dir: &Path,
    write_state: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let previous_engine = backup_dir.join("previous-engine");
    let previous_state = backup_dir.join("previous-state");
    let had_engine = destination.exists();
    let had_state = state.exists();
    if had_engine {
        fs::copy(destination, &previous_engine)?;
    }
    if had_state {
        fs::copy(state, &previous_state)?;
    }
    fs::rename(staged, destination)?;
    if let Err(error) = write_state() {
        let _ = restore_snapshot(destination, &previous_engine, had_engine);
        let _ = restore_snapshot(state, &previous_state, had_state);
        return Err(error);
    }
    Ok(())
}

/// Install a verified package's engine and notifier into the plugin; the
/// previous engine and version state are snapshotted into `backup_dir`.
pub(crate) fn install_engine_from(
    plugin_dir: &Path,
    package: &Path,
    target: &str,
    backup_dir: &Path,
) -> Result<(), &'static str> {
    let source = package_engine(package);
    let destination = engine_path(plugin_dir);
    let state = state_path(plugin_dir);
    fs::create_dir_all(release_dir(plugin_dir)).map_err(|_| "engine")?;
    let staged = destination.with_extension(format!("new-{}", std::process::id()));
    fs::copy(&source, &staged).map_err(|_| "engine")?;
    let permissions = fs::metadata(&source).map_err(|_| "engine")?.permissions();
    fs::set_permissions(&staged, permissions).map_err(|_| "engine")?;
    if !engine_matches(&staged, target) {
        let _ = fs::remove_file(&staged);
        return Err("engine");
    }
    replace_engine_and_state(&destination, &staged, &state, backup_dir, || {
        write_engine_state(plugin_dir, target)
    })
    .map_err(|_| "engine")?;
    let notifier_name = format!("{}-notifier", runtime_name(plugin_dir));
    let notifier = package.join("target/release").join(&notifier_name);
    if notifier.is_file() {
        let _ = fs::copy(notifier, release_dir(plugin_dir).join(notifier_name));
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    let source = format!("{}/.", source.display());
    success("cp", &["-R", &source, &destination.display().to_string()])
        .then_some(())
        .ok_or_else(|| std::io::Error::other("could not copy tree"))
}

fn synchronize_tarball_source(plugin_dir: &Path, package: &Path) -> std::io::Result<()> {
    let replacement = update_sibling(plugin_dir, "replacement")?;
    let backup = update_sibling(plugin_dir, "backup")?;
    fs::create_dir(&replacement)?;

    let staged = copy_tree(package, &replacement);
    if let Err(error) = staged {
        let _ = fs::remove_dir_all(&replacement);
        return Err(error);
    }

    if let Err(error) = fs::rename(plugin_dir, &backup) {
        let _ = fs::remove_dir_all(&replacement);
        return Err(error);
    }
    if let Err(error) = fs::rename(&replacement, plugin_dir) {
        if fs::rename(&backup, plugin_dir).is_err() {
            // Last-resort restore: keep the original tree available even when
            // a second rename fails (for example, an injected filesystem fault).
            let _ = fs::create_dir(plugin_dir);
            if copy_tree(&backup, plugin_dir).is_ok() {
                let _ = fs::remove_dir_all(&backup);
            }
        }
        let _ = fs::remove_dir_all(&replacement);
        return Err(error);
    }
    let _ = fs::remove_dir_all(backup);
    Ok(())
}

fn tarball_install(plugin_dir: &Path, target: &str, package: &Path) -> Result<(), &'static str> {
    synchronize_tarball_source(plugin_dir, package).map_err(|_| "copy")?;
    if !engine_matches(&engine_path(plugin_dir), target) {
        return Err("engine");
    }
    write_engine_state(plugin_dir, target).map_err(|_| "engine")
}

/// Load the installed release's own entrypoint, then reopen the view if it was
/// open, so a rollback never assumes commands that release lacks.
pub(crate) fn reenter(plugin_dir: &Path, was_open: bool) {
    let entrypoint = plugin_dir.join(format!("{}.tmux", runtime_name(plugin_dir)));
    let _ = Command::new("bash").arg(entrypoint).status();
    if !was_open {
        return;
    }
    let toggle = plugin_dir.join("scripts/toggle.sh");
    if toggle.is_file() {
        let _ = Command::new("bash").arg(toggle).status();
    } else {
        let _ = Command::new(engine_path(plugin_dir)).arg("toggle").status();
    }
}

/// Switch source and engine to a release, then re-enter through that release's
/// own public entrypoint so rollbacks do not assume new commands exist.
pub fn update(plugin_dir: &Path, requested: &str) -> i32 {
    let Some(target) = resolve_target(plugin_dir, requested) else {
        return fail("no release to switch to");
    };
    let Some(current) = manifest_tag(plugin_dir) else {
        return fail("could not read package version");
    };
    if target == current {
        crate::mux::note(&format!("already on {target}"));
        return 0;
    }

    let refuse = |reason: &str| match reason {
        "dirty" => fail(&format!(
            "uncommitted changes in {} — commit or stash first",
            plugin_dir.display()
        )),
        "status" => fail(&format!(
            "could not inspect working tree in {}",
            plugin_dir.display()
        )),
        "unknown" => fail(&format!("unknown release {target}")),
        "checkout" => fail(&format!("could not check out {target}")),
        "fetch" => fail(&format!("could not download {target}")),
        "engine" => fail(&format!("could not install engine for {target}")),
        "busy" => fail("another tmux server or popup is using agenmux; close it and retry"),
        _ => fail(&format!("could not write to {}", plugin_dir.display())),
    };
    let git_install_dir = plugin_dir.join(".git").exists();
    // Refuse a dirty checkout before closing anything.
    if git_install_dir {
        if let Err(reason) = git_previous(plugin_dir) {
            return refuse(reason);
        }
    }

    crate::mux::note(&format!("switching to {target}…"));
    // Everything that needs the network happens first, with this tree's own
    // verified installer, before anything closes or the install is locked.
    let Ok(scratch) = Scratch::new("agenmux-up") else {
        return refuse("scratch");
    };
    if git_install_dir {
        let _ = git_success(plugin_dir, &["fetch", "--tags", "--quiet", "origin"]);
        if git_tag_commit(plugin_dir, &target).is_none() {
            return refuse("unknown");
        }
    }
    let package = match fetch_package(plugin_dir, &target, &scratch.0) {
        Ok(package) => package,
        Err(reason) => return refuse(reason),
    };

    let pause = match crate::autoupdate::pause(plugin_dir) {
        Ok(pause) => pause,
        Err(error) => return fail(&error),
    };
    // This server's view releases its installation lease first; a lease still
    // held afterwards belongs to another tmux server or an open popup.
    let view = crate::mux::close_view();
    // A closed daemon takes seconds to exit and release its lease.
    let result = crate::autoupdate::exclusive(plugin_dir, Duration::from_secs(20))
        .map_err(|()| "busy")
        .and_then(|_lock| {
            if git_install_dir {
                let previous = git_previous(plugin_dir)?;
                git_checkout_tag(plugin_dir, &target)?;
                if let Err(reason) = install_engine_from(plugin_dir, &package, &target, &scratch.0)
                {
                    let _ = git_success(plugin_dir, &["checkout", "--quiet", &previous]);
                    return Err(reason);
                }
                Ok(())
            } else {
                tarball_install(plugin_dir, &target, &package)
            }
        });
    // Reopen whichever release is installed now: the target, or the old one.
    view.reopen(plugin_dir);
    if let Err(reason) = result {
        if let Some(pause) = pause {
            pause.undo();
        }
        return refuse(reason);
    }
    crate::autoupdate::switched(plugin_dir);
    crate::mux::note(&format!("now on {target}"));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_sort_numerically() {
        assert_eq!(compare_tags("v1.10.0", "v1.9.9"), Ordering::Greater);
        assert_eq!(compare_tags("v1.0", "v1.0.0"), Ordering::Equal);
        assert_eq!(compare_tags("v1.2.3-rc1", "v1.2.2"), Ordering::Greater);
        assert_eq!(compare_tags("v1.2.3", "v1.2.3-rc1"), Ordering::Greater);
        assert_eq!(compare_tags("v1.2.3-rc10", "v1.2.3-rc2"), Ordering::Greater);
    }

    #[test]
    fn picker_and_manual_updates_accept_the_same_releases() {
        let scratch = Scratch::new("agenmux-release-tags").unwrap();
        let dir = &scratch.0;
        assert!(cached_tags(dir).is_empty());
        assert_eq!(cached_latest(dir), None);
        atomic_write(&legacy_tags_file(dir), "v1.9\nvnext\nv1.10\nv1.10-rc1\n").unwrap();
        atomic_write(&legacy_latest_file(dir), "v1.10\n").unwrap();
        assert_eq!(cached_tags(dir), ["v1.10", "v1.10-rc1", "v1.9"]);
        assert_eq!(resolve_target(dir, "latest").as_deref(), Some("v1.10"));
        assert_eq!(update_available(dir, "v1.9").as_deref(), Some("v1.10"));
        atomic_write(&tags_file(dir), "vnext\nv1.2.3-rc.1\nv1.0\nv1.2.3\n").unwrap();
        assert_eq!(cached_tags(dir), ["v1.2.3", "v1.2.3-rc.1", "v1.0"]);
        assert_eq!(resolve_target(dir, "vnext"), None);
        for tag in cached_tags(dir) {
            assert_eq!(resolve_target(dir, &tag), Some(tag));
        }
        atomic_write(&latest_file(dir), "v1.2.3\n").unwrap();
        assert_eq!(resolve_target(dir, "latest").as_deref(), Some("v1.2.3"));
        assert_eq!(
            update_available(dir, "v1.2.3-rc1").as_deref(),
            Some("v1.2.3")
        );
        // An invalid canonical cache must not resurrect stale legacy data.
        atomic_write(&latest_file(dir), "vnext\n").unwrap();
        assert_eq!(cached_latest(dir), None);
    }

    #[test]
    fn update_notice_only_for_a_newer_release() {
        let scratch = Scratch::new("agenmux-release-notice").unwrap();
        let dir = &scratch.0;
        assert_eq!(update_available(dir, "v1.2.3"), None);
        for tag in [
            "v1.2.3",
            "v1.2.3.0",
            "v1.2.3-rc.1",
            "v1.2.2",
            "garbage",
            "v9;invalid",
        ] {
            atomic_write(&latest_file(dir), &format!("{tag}\n")).unwrap();
            assert_eq!(update_available(dir, "v1.2.3"), None, "{tag}");
        }
        atomic_write(&latest_file(dir), "v1.2.4\n").unwrap();
        assert_eq!(update_available(dir, "v1.2.3").as_deref(), Some("v1.2.4"));
    }

    #[test]
    fn late_state_write_failure_restores_previous_engine_and_state() {
        let scratch = Scratch::new("agenmux-state-failure-test").unwrap();
        let destination = scratch.0.join("agenmux");
        let staged = scratch.0.join("agenmux-new");
        let state = scratch.0.join(".agenmux-version");
        fs::write(&destination, "old engine\n").unwrap();
        fs::write(&staged, "new engine\n").unwrap();
        fs::write(&state, "v0.1.1\nold-revision\n").unwrap();

        let result = replace_engine_and_state(
            &destination,
            &staged,
            &state,
            &scratch.0,
            || -> std::io::Result<()> {
                fs::write(&state, "v0.1.0\nnew-revision\n")?;
                Err(std::io::Error::other("forced late state failure"))
            },
        );

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(destination).unwrap(), "old engine\n");
        assert_eq!(fs::read_to_string(state).unwrap(), "v0.1.1\nold-revision\n");
    }

    #[test]
    fn release_targets_are_boring() {
        assert!(valid_tag("v1.2.3"));
        assert!(valid_tag("v1.2.3-rc1"));
        assert!(!valid_tag("latest"));
        assert!(!valid_tag("v;rm"));
        assert!(!valid_tag("v1;rm"));
    }
}

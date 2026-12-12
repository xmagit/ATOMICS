//! Host Git commands for ordinary checkouts and sandbox worktrees.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use glob::Pattern;
use serde::{Deserialize, Serialize};

use crate::diff::{FileDiff, WorktreeDiff, parse_unified};

mod host;
pub use host::set_transport_mount_inventory;
mod landing;
mod lfs;
pub use lfs::materialize_verification_lfs;
mod staging;
pub use landing::{
    IntegrationOptions, check_integration_ready, land_fast_forward, reconcile_landing, report_time, task_commit,
};

const MAX_UNTRACKED_BYTES: u64 = 512 * 1024;

/// How long host git may run. A sandbox can put a FIFO where git reads, and git waits on it for
/// good. Most of what ATOMICS asks git is quick; checkouts, merges and fetches can take as long as
/// the repository is big or the network slow, and stopping one halfway leaves it half done.
const QUICK: Duration = Duration::from_secs(120);
const SLOW: Duration = Duration::from_secs(30 * 60);

/// [`QUICK`] in milliseconds, unless a test that makes git wait shortened it.
#[cfg(any(test, feature = "test-support"))]
static QUICK_MILLIS: AtomicU64 = AtomicU64::new(QUICK.as_millis() as u64);

/// Shortens how long quick host git may run in this process, for a test that makes git wait.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn set_quick_timeout(limit: Duration) {
    QUICK_MILLIS.store(limit.as_millis() as u64, Ordering::Relaxed);
}

fn quick() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    return Duration::from_millis(QUICK_MILLIS.load(Ordering::Relaxed));
    #[cfg(not(any(test, feature = "test-support")))]
    QUICK
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub root: PathBuf,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub branch: Option<String>,
    /// False when the files git listed this entry from do not lead back to it as git made them,
    /// or a sandbox can write the folder: shown, but ATOMICS never runs git in it or removes it.
    pub trusted: bool,
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    if let ["add", paths @ ..] = args {
        return staging::stage(dir, paths).map(|_| String::new());
    }
    if let ["worktree", "add", options @ ..] = args {
        // worktree add normally starts another Git to populate the checkout. Register
        // it first and explicitly enter the checked location through the same boundary.
        let mut rest = options;
        loop {
            match rest {
                ["-b" | "-B" | "--reason", _, tail @ ..] => rest = tail,
                ["--", tail @ ..] => {
                    rest = tail;
                    break;
                }
                [flag, tail @ ..] if flag.starts_with('-') => rest = tail,
                _ => break,
            }
        }
        let path = dir.join(rest.first().context("worktree add needs a destination")?);
        let checkout = !options.contains(&"--no-checkout");
        let mut registration = vec!["worktree", "add"];
        if checkout {
            registration.push("--no-checkout");
        }
        registration.extend_from_slice(options);
        let command = command(dir, &registration)?.worktree_destination(path.clone());
        let registered = run(command, &registration, None, SLOW)?;
        if checkout {
            ensure!(
                resolve_pins(&path)?.common_dir == Some(common_dir(dir)?),
                "new worktree does not belong to its repository"
            );
            git(&path, &["read-tree", "--reset", "-u", "HEAD"])?;
        }
        return Ok(registered);
    }
    run(command(dir, args)?, args, None, timeout(args))
}

/// [`git`] with `input` on git's standard input.
pub fn git_input(dir: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    run(command(dir, args)?, args, Some(input), timeout(args))
}

/// Run a publish operation with credentials supplied by the host relay.
pub fn push_with_relay(dir: &Path, url: &str, refspec: &str, env: &HashMap<String, String>) -> Result<()> {
    let args = ["push", "--", url, refspec];
    let mut cmd = command(dir, &args)?;
    cmd.envs(env.iter().filter(|(key, _)| {
        *key == "GIT_CONFIG_COUNT" || key.starts_with("GIT_CONFIG_KEY_") || key.starts_with("GIT_CONFIG_VALUE_")
    }));
    let result = output(cmd, &args, None, SLOW)?;
    ensure!(result.status.success(), "GitHub push refused or failed; check the relay audit status");
    Ok(())
}

fn timeout(args: &[&str]) -> Duration {
    let mut rest = args;
    while let ["-c", _, tail @ ..] = rest {
        rest = tail;
    }
    match rest {
        ["worktree", "add" | "remove", ..] | ["add" | "checkout" | "commit" | "fetch" | "merge" | "switch", ..] => SLOW,
        _ => quick(),
    }
}

/// Whether `ancestor` is an ancestor of `descendant` in `dir`'s repository, or `None` when git
/// answers neither, as when one of them names no commit there.
pub fn is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> Result<Option<bool>> {
    let (ancestor, descendant) = (qualify_revision(dir, ancestor)?, qualify_revision(dir, descendant)?);
    let args = ["merge-base", "--is-ancestor", "--", &ancestor, &descendant];
    let output = output(command(dir, &args)?, &args, None, timeout(&args))?;
    Ok(match output.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        Some(_) => None,
        None => bail!("git {} was stopped by {}", args.join(" "), output.status),
    })
}

/// Whether every change `rev` made since it parted from `into` is already in `into`, as after a squash merge:
/// merging it would change nothing. A conflict, unrelated histories or a git that cannot tell all say no.
pub fn changes_contained(dir: &Path, rev: &str, into: &str) -> Result<bool> {
    let (rev, into) = (qualify_revision(dir, rev)?, qualify_revision(dir, into)?);
    let args = ["merge-tree", "--write-tree", "--no-messages", "--", &into, &rev];
    let output = output(command(dir, &args)?, &args, None, timeout(&args))?;
    if output.status.code() != Some(0) {
        return Ok(false);
    }
    let merged = String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or_default().trim().to_string();
    let tree = commit_of(dir, &format!("{into}^{{tree}}"))?;
    Ok(!merged.is_empty() && tree.as_deref() == Some(merged.as_str()))
}

/// The commit `rev` names in `dir`'s repository, or `None` when it names none there. Unlike
/// [`git`], a git that did not finish is an error, never `None`.
pub fn commit_of(dir: &Path, rev: &str) -> Result<Option<String>> {
    let rev = qualify_revision(dir, rev)?;
    let args = ["rev-parse", "--verify", "--quiet", "--end-of-options", &rev];
    let output = output(command(dir, &args)?, &args, None, timeout(&args))?;
    Ok(match output.status.code() {
        Some(0) => Some(String::from_utf8_lossy(&output.stdout).trim().to_string()),
        Some(_) => None,
        None => bail!("git {} was stopped by {}", args.join(" "), output.status),
    })
}

/// Runs a git `command` for at most `timeout`, then kills it and everything it started, and fails
/// unless git succeeds.
fn run(command: impl Into<host::Invocation>, args: &[&str], input: Option<&[u8]>, timeout: Duration) -> Result<String> {
    let output = output(command, args, input, timeout)?;
    if !output.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    // These names address later ref writes. A replacement character could name a different ref.
    let mut operation = args;
    while let ["-c", _, rest @ ..] = operation {
        operation = rest;
    }
    if matches!(operation, ["for-each-ref" | "symbolic-ref", ..])
        || matches!(operation, ["fetch", options @ ..] if options.contains(&"--porcelain"))
    {
        return String::from_utf8(output.stdout).context("non-UTF-8 Git ref name");
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// All pipes are drained concurrently. Capture limits apply before allocating or writing
/// any temporary files. Full-output callers fail rather than act on a clipped result.
fn output(
    command: impl Into<host::Invocation>,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output> {
    const LIMIT: usize = 32 * 1024 * 1024;
    let output = output_limited(command, args, input, timeout, LIMIT + 1)?;
    ensure!(output.stdout.len() <= LIMIT, "git output exceeds {LIMIT} bytes");
    Ok(output)
}

fn output_limited(
    command: impl Into<host::Invocation>,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
    limit: usize,
) -> Result<Output> {
    use std::io::Read;
    let mut command = command.into();
    let (status, mut stdout, stderr) = collect_output(&mut command, args, input, timeout, move |stream| {
        let mut bytes = Vec::new();
        stream.take(limit as u64).read_to_end(&mut bytes)?;
        let full = bytes.len() == limit;
        Ok((bytes, full))
    })?;
    if status.success() {
        command.finish(args, &mut stdout)?;
    }
    Ok(Output { status, stdout, stderr })
}

fn collect_output<T: Send + 'static>(
    command: &mut host::Invocation,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
    collect: impl FnOnce(std::io::BufReader<std::os::unix::net::UnixStream>) -> Result<(T, bool)> + Send + 'static,
) -> Result<(std::process::ExitStatus, T, Vec<u8>)> {
    use std::io::{BufReader, Read, Write};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    let shown = format!("git {}", args.join(" "));
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let (stdout, out_writer) = UnixStream::pair()?;
    // A capped reader can finish before the waiting thread stops the producer.
    // Keep the socket open until exit so a concurrent write cannot turn the cap
    // into an EPIPE error reported as an ordinary nonzero process exit.
    let _stdout_guard = stdout.try_clone()?;
    let (mut stderr, err_writer) = UnixStream::pair()?;
    command.stdout(OwnedFd::from(out_writer.try_clone()?)).stderr(OwnedFd::from(err_writer.try_clone()?));
    let close_writers = || {
        // A descendant can retain its socket after Git exits. Shut down the shared
        // writing endpoint; bytes Git already produced remain queued for the reader.
        let _ = out_writer.shutdown(std::net::Shutdown::Write);
        let _ = err_writer.shutdown(std::net::Shutdown::Write);
    };
    // SAFETY: setsid is async-signal-safe. A fresh child is not a process group leader.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().with_context(|| format!("running {shown}"))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let input = input.to_vec();
        std::thread::spawn(move || stdin.write_all(&input));
    }
    let group = child.id() as i32;
    enum Event<T> {
        Stdout(Result<(T, bool)>),
        Stderr(std::io::Result<Vec<u8>>),
        Exit(std::io::Result<std::process::ExitStatus>),
    }
    let (sender, events) = std::sync::mpsc::channel();
    let tx = sender.clone();
    std::thread::spawn(move || tx.send(Event::Stdout(collect(BufReader::new(stdout)))));
    let tx = sender.clone();
    std::thread::spawn(move || {
        let result = (|| {
            let mut bytes = Vec::new();
            (&mut stderr).take(32 * 1024).read_to_end(&mut bytes)?;
            std::io::copy(&mut stderr, &mut std::io::sink())?;
            Ok(bytes)
        })();
        tx.send(Event::Stderr(result))
    });
    std::thread::spawn(move || sender.send(Event::Exit(child.wait())));
    let deadline = Instant::now() + timeout;
    let (mut captured, mut errors, mut status) = (None, None, None);
    let stop = || {
        // SAFETY: setsid made this child the leader of its own process group.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    };
    while captured.is_none() || errors.is_none() || status.is_none() {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Event::Stdout(result)) => {
                if !matches!(&result, Ok((_, false))) && status.is_none() {
                    stop();
                }
                captured = Some(result);
            }
            Ok(Event::Stderr(result)) => errors = Some(result),
            Ok(Event::Exit(result)) => {
                close_writers();
                status = Some(result);
            }
            Err(_) => {
                stop();
                close_writers();
                bail!("{shown} did not finish within {} s, and was stopped", timeout.as_secs());
            }
        }
    }
    let (value, stopped) = captured.unwrap()?;
    let status = status.unwrap()?;
    let status = if stopped && matches!(status.signal(), Some(libc::SIGPIPE | libc::SIGKILL)) {
        std::process::ExitStatus::from_raw(0)
    } else {
        status
    };
    Ok((status, value, errors.unwrap()?))
}

/// `git -C dir args`. In a repository a sandbox works in, git runs with the locations [`pin`]ned
/// for its folder, or checked against them for the repository's other checkouts, never the ones
/// the folder names now; and without hooks or fsmonitor, which can name programs the sandbox wrote.
/// Git never prompts on the terminal: it starts in a new session without a controlling terminal.
fn command(dir: &Path, args: &[&str]) -> Result<host::Invocation> {
    ensure_git_allowed(dir)?;
    if matches!(args.first(), Some(&"rev-parse" | &"show-ref" | &"merge-base")) {
        for arg in args.iter().filter(|arg| arg.starts_with("refs/heads/")) {
            let name = arg.split(['^', '~']).next().unwrap();
            // Ref probes must refuse special loose refs before git opens them. Object and
            // log reads are still bounded by the runner, and belong on background workers.
            loose_ref_exists(&common_dir(dir)?, name)?;
        }
    }
    let stored = locate(dir)?;
    let pins = match stored.as_ref() {
        Some(pins) => pins.clone(),
        None => discover(dir)?,
    };
    let real = dir.canonicalize()?;
    let registered = pins.common_dir.as_deref().is_some_and(registered_common);
    let mut command = host::process(registered);
    command.arg("-C").arg(&real);
    let mut subargs = args;
    while let ["-c", setting, tail @ ..] = subargs {
        command.args(["-c", setting]);
        subargs = tail;
    }
    if stored.is_none() && matches!(subargs, ["init", ..]) && !real.join(".git").exists() {
        command.env("GIT_DIR", real.join(".git")).args(subargs);
        return host::Invocation::repository(command);
    }
    if let ["clone", "--no-checkout", "--", source, destination] = subargs {
        let source = Path::new(source);
        let destination = Path::new(destination);
        ensure!(
            stored.is_none()
                && pins.git_dir.is_none()
                && source.parent() == Some(dir)
                && source.symlink_metadata()?.is_file()
                && destination.parent() == Some(dir)
                && !destination.try_exists()?,
            "verification clone requires a new checkout beside its bundle"
        );
        command.args(subargs);
        return host::Invocation::repository(command);
    }
    let (Some(git_dir), Some(common)) = (&pins.git_dir, &pins.common_dir) else {
        ensure!(
            stored.is_none(),
            "{} was outside any git repository when its sandbox started, so git does not run there",
            pins.work_tree.display()
        );
        ensure!(
            matches!(subargs, ["init", ..] | ["check-ref-format", ..] | ["config", "--global", ..]),
            "not a git repository: {}",
            dir.display()
        );
        command.env("GIT_DIR", dir.canonicalize()?.join(".git")).args(subargs);
        return host::Invocation::repository(command);
    };
    ensure!(real.starts_with(&pins.work_tree), "path left its recorded worktree");
    command.env("GIT_DIR", git_dir).env("GIT_COMMON_DIR", common).env("GIT_WORK_TREE", &pins.work_tree);
    let settings = host::configure(common, git_dir, &pins.work_tree, registered)?;
    if let ["--literal-pathspecs", tail @ ..] = subargs {
        command.arg("--literal-pathspecs");
        subargs = tail;
    }
    let (verb, rest) = subargs.split_first().context("missing git command")?;
    ensure!(!verb.starts_with('-'), "unsupported global Git option");
    ensure!(*verb != "add", "host staging requires confined file reads");
    if *verb == "config"
        && (rest.contains(&"--file") || rest.contains(&"--local") || matches!(rest, [key, _] if !key.starts_with('-')))
    {
        // The config builtin edits this named file as data in a neutral directory.
        let mut config = host::base();
        config.args(["config", "--no-includes"]);
        if rest.contains(&"--file") {
            let ["--file", file, "user.name" | "user.email", _] = rest else {
                bail!("explicit config files are only used for worktree identity");
            };
            let file = Path::new(file);
            let folder = common.join("atomics-identities");
            ensure!(
                file.parent() == Some(folder.as_path())
                    && folder.symlink_metadata()?.is_dir()
                    && file.symlink_metadata()?.is_file(),
                "invalid identity file"
            );
        } else {
            config.arg("--file").arg(common.join("config"));
        }
        config.args(rest.iter().filter(|a| **a != "--local"));
        return Ok(config.into());
    }
    if matches!(subargs, ["worktree", "add", ..]) {
        let worktrees = common.join("worktrees");
        match std::fs::create_dir(&worktrees) {
            Ok(()) => (),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                ensure!(worktrees.symlink_metadata()?.is_dir(), "invalid worktrees directory")
            }
            Err(err) => return Err(err.into()),
        }
    }
    // Ref and worktree metadata remain available for inspecting or repairing
    // a project whose content driver is unavailable.
    let drivers = match subargs {
        _ if !registered => host::Drivers::Disabled,
        ["check-ref-format" | "rev-parse" | "show-ref" | "merge-base" | "symbolic-ref", ..]
        | ["remote"]
        | ["worktree", "list", ..] => host::Drivers::Disabled,
        ["fetch" | "push", ..] => host::Drivers::Transport,
        _ => host::Drivers::Content,
    };
    let cmd = host::Invocation::for_project(command, common, &pins.work_tree, registered, drivers)?;
    let writes_config = matches!(*verb, "remote" | "branch" | "switch" | "checkout" | "push" | "fetch");
    let mut command = cmd.content(common, &pins.work_tree, settings, writes_config, registered, drivers)?;
    command.arg(verb);
    match *verb {
        "status" => {
            command.arg("--ignore-submodules=dirty");
        }
        "diff" | "diff-tree" | "diff-files" | "diff-index" | "show" | "log" => {
            command.args(["--no-ext-diff", "--no-textconv", "--ignore-submodules=dirty"]);
        }
        _ => {}
    }
    command.args(rest);
    Ok(command)
}

/// Where host git finds `dir`'s repository, when a sandbox works in that repository: the pins of
/// the sandbox's folder, or for another checkout of the repository the locations its `.git`
/// names, with the common dir from the pins. `None` for a repository no sandbox works in.
/// Refuses folders inside a pinned git dir or common dir: a sandbox writes there, and a
/// repository it plants there has a config of its own.
fn locate(dir: &Path) -> Result<Option<GitPins>> {
    let pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let located = locate_pins(dir, &pinned)?;
    if let Some(common) = located.as_ref().and_then(|pins| pins.common_dir.as_ref()) {
        check_admin_folders(&pinned, common)?;
    }
    Ok(located)
}

/// Identify only a recorded repository, before inspecting its sandbox-writable admin files.
/// Git commands must use `locate`, which also validates those files.
fn locate_pins(dir: &Path, pinned: &[GitPins]) -> Result<Option<GitPins>> {
    if pinned.is_empty() {
        return Ok(None);
    }
    let real = std::fs::canonicalize(dir).ok();
    let given = || std::iter::once(dir).chain(real.as_deref());
    if let Some(folder) = git_folders(pinned).find(|folder| given().any(|path| path.starts_with(folder))) {
        bail!(
            "{} is inside {}, a git folder a sandbox writes, so git does not run there",
            dir.display(),
            folder.display()
        );
    }
    let innermost = pinned
        .iter()
        .filter(|pins| given().any(|path| path.starts_with(&pins.work_tree)))
        .max_by_key(|pins| pins.work_tree.components().count());
    if let Some(pins) = innermost {
        return Ok(Some(pins.clone()));
    }
    let Some(real) = real else { return Ok(None) };
    let commons: Vec<&Path> = pinned.iter().filter_map(|pins| pins.common_dir.as_deref()).collect();
    // Git's own search: the first folder up from `dir` with a `.git`.
    let Some(top) = real.ancestors().find(|top| top.join(".git").symlink_metadata().is_ok()) else { return Ok(None) };
    let dot_git = top.join(".git");
    let (git_dir, common) = if dot_git.symlink_metadata()?.is_dir() {
        let Some(common) = std::fs::canonicalize(&dot_git).ok().filter(|git_dir| commons.contains(&git_dir.as_path()))
        else {
            return Ok(None);
        };
        (common.clone(), common)
    } else {
        let Some(git_dir) = read_regular_file(&dot_git, 4096)
            .ok()
            .and_then(|text| text.trim().strip_prefix("gitdir: ").and_then(|to| top.join(to).canonicalize().ok()))
        else {
            return Ok(None);
        };
        let Some(common) = commons.iter().find(|common| git_dir.parent() == Some(&common.join("worktrees"))) else {
            return Ok(None);
        };
        let back = read_regular_file(&git_dir.join("gitdir"), 4096)?;
        ensure!(git_dir.join(back.trim_end()).canonicalize()? == dot_git, "linked worktree backlink changed");
        (git_dir, common.to_path_buf())
    };
    Ok(Some(GitPins { work_tree: top.to_path_buf(), git_dir: Some(git_dir), common_dir: Some(common) }))
}

/// The pinned git dirs and common dirs: sandboxes write in them.
fn git_folders(pinned: &[GitPins]) -> impl Iterator<Item = &Path> {
    pinned.iter().flat_map(|pins| pins.git_dir.iter().chain(&pins.common_dir)).map(PathBuf::as_path)
}

/// Checks the git folder of every sandboxed worktree of the repository at `common`: git on this
/// machine reads them all, to list worktrees or to see which branches they have checked out.
fn check_admin_folders(pinned: &[GitPins], common: &Path) -> Result<()> {
    // Git's refs backend can reread commondir instead of honoring GIT_COMMON_DIR. A main
    // common dir has no such file; linked admin dirs must still name the recorded common dir.
    ensure!(
        common.join("commondir").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "{} has an unexpected commondir; repair it before host git runs",
        common.display()
    );
    for pins in pinned.iter().filter(|pins| pins.common_dir.as_deref() == Some(common)) {
        if let Some(git_dir) = pins.git_dir.as_deref().filter(|git_dir| *git_dir != common) {
            check_admin_folder(git_dir)?;
            if git_dir.symlink_metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            let recorded = read_regular_file(&git_dir.join("commondir"), 4096)?;
            ensure!(
                git_dir.join(recorded.trim()).canonicalize().ok().as_deref() == Some(common),
                "{}'s commondir changed; repair it before host git runs",
                git_dir.display()
            );
        }
    }
    Ok(())
}

/// Refuses a worktree's git folder that holds anything but files and folders. Git reads the files
/// in it without checking what they are: it waits for good on a FIFO a sandbox puts in place of
/// `HEAD`, `commondir`, `gitdir`, `index` or `locked`, and reads a link to /dev/zero forever.
fn check_admin_folder(git_dir: &Path) -> Result<()> {
    match git_dir.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        metadata => ensure!(metadata?.is_dir(), "{} is not a regular git admin folder", git_dir.display()),
    }
    let mut pending = vec![(git_dir.to_path_buf(), 0)];
    let mut checked = 0;
    while let Some((folder, depth)) = pending.pop() {
        checked += 1;
        ensure!(depth <= 64 && checked <= 100_000, "{} is too large to check safely", git_dir.display());
        check_admin_entries(&folder, depth, &mut pending)?;
    }
    Ok(())
}

fn check_admin_entries(folder: &Path, depth: usize, pending: &mut Vec<(PathBuf, usize)>) -> Result<()> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", folder.display())),
    };
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        ensure!(
            kind.is_file() || kind.is_dir(),
            "{} is not a file or folder, which git would wait on or read without end, so git does not run in \
             this repository",
            entry.path().display()
        );
        if kind.is_dir() {
            pending.push((entry.path(), depth + 1));
        }
    }
    Ok(())
}

/// The text of a small regular file, read without following a link at its end or waiting on a FIFO.
pub fn read_regular_file(path: &Path, limit: u64) -> Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= limit, "{} is not a small regular file", path.display());
    let mut text = String::new();
    file.take(limit.saturating_add(1)).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= limit, "{} grew beyond its size limit", path.display());
    Ok(text)
}

/// Where git finds the repository of a folder a sandbox works in, recorded when its session
/// starts. The sandbox can write the files git otherwise reads for this: a worktree's `.git`
/// file, its `commondir`, a main checkout's `.git/commondir`. Followed on this machine, they
/// lead to a repository config of the sandbox's own, whose `core.fsmonitor` git runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPins {
    pub work_tree: PathBuf,
    /// `None` when the folder was outside any repository: git never runs there.
    pub git_dir: Option<PathBuf>,
    pub common_dir: Option<PathBuf>,
}

static PINNED: LazyLock<Mutex<Vec<GitPins>>> = LazyLock::new(Mutex::default);

// Trust the registered repository's common directory, never an arbitrary checkout
// encountered during discovery. A replacement directory needs separate registration.
static REGISTERED: LazyLock<Mutex<HashMap<PathBuf, (u64, u64)>>> = LazyLock::new(Mutex::default);

pub fn set_registered_projects(projects: impl IntoIterator<Item = PathBuf>) {
    use std::os::unix::fs::MetadataExt;
    let registered = projects
        .into_iter()
        .filter_map(|project| {
            if crate::workspace::untrusted(&project).is_some() {
                return None;
            }
            let common = discover(&project).ok()?.common_dir?;
            let meta = common.symlink_metadata().ok()?;
            meta.is_dir().then(|| (common, (meta.dev(), meta.ino())))
        })
        .collect();
    *REGISTERED.lock().unwrap_or_else(|e| e.into_inner()) = registered;
}

fn registered_common(common: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let registered = REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(id) = registered.get(common) else { return false };
    common.symlink_metadata().is_ok_and(|m| m.is_dir() && (m.dev(), m.ino()) == *id)
        && common.join("config").symlink_metadata().is_ok_and(|m| m.is_file() && m.nlink() == 1)
        && crate::workspace::untrusted(common).is_none()
        && !sandbox_writable(common)
}

/// Common directories that must stay protected when new or existing sandboxes
/// mount a workspace. Includes configured repositories currently covered by a pin.
pub fn registered_common_dirs() -> Vec<PathBuf> {
    REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
}

fn sandbox_writable(path: &Path) -> bool {
    use crate::paths::at_or_below;
    PINNED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|pin| {
        let common = pin.common_dir.as_deref();
        let admin = pin.git_dir.as_deref();
        if at_or_below(path, &pin.work_tree) && !(common == admin && common.is_some_and(|c| at_or_below(path, c))) {
            return true;
        }
        admin != common
            && (admin.is_some_and(|a| at_or_below(path, a))
                || common.is_some_and(|c| ["objects", "refs"].iter().any(|name| at_or_below(path, &c.join(name)))))
    })
}

// Keyed by the host-only record, so repairing one record cannot clear another's refusal.
type GitRefusals = HashMap<PathBuf, (Option<PathBuf>, String)>;
static REFUSED: LazyLock<Mutex<GitRefusals>> = LazyLock::new(Mutex::default);
static REFUSAL_SCANS: LazyLock<Mutex<HashMap<PathBuf, HashSet<PathBuf>>>> = LazyLock::new(Mutex::default);

/// Forget only refusals whose records disappeared from a successfully read ownership scope.
/// Other homes, unreadable directories and records still present retain their refusals.
pub fn refresh_git_refusals(home: &Path, mut records: HashSet<PathBuf>, unreadable: &HashSet<PathBuf>) {
    let mut scans = REFUSAL_SCANS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(previous) = scans.get(home) {
        records.extend(previous.iter().filter(|record| unreadable.iter().any(|dir| record.starts_with(dir))).cloned());
    }
    let previous = scans.insert(home.into(), records.clone());
    if let Some(previous) = previous {
        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        for record in previous.difference(&records) {
            refused.remove(record);
        }
    }
}

pub fn refuse_git(record: &Path, pins: Option<&GitPins>, reason: String) {
    REFUSED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(record.to_path_buf(), (pins.map(|pins| pins.work_tree.clone()), reason));
}

pub fn allow_git(record: &Path) {
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).remove(record);
}

/// A broken owned pin must not turn a sandboxed folder back into an ordinary Git checkout.
/// Legacy records without a second copy cannot identify that folder, so they stop all host Git.
pub fn git_refusal(dir: &Path) -> Option<String> {
    lookup_git_refusal(&REFUSED.lock().unwrap_or_else(|e| e.into_inner()), dir, || dir.canonicalize().ok())
}

fn lookup_git_refusal(
    refused: &GitRefusals,
    dir: &Path,
    canonicalize: impl FnOnce() -> Option<PathBuf>,
) -> Option<String> {
    if refused.is_empty() {
        return None;
    }
    let real = canonicalize();
    refused.values().find_map(|(folder, reason)| {
        folder
            .as_ref()
            .is_none_or(|folder| dir.starts_with(folder) || real.as_ref().is_some_and(|r| r.starts_with(folder)))
            .then(|| reason.clone())
    })
}

fn ensure_git_allowed(dir: &Path) -> Result<()> {
    if let Some(reason) = git_refusal(dir) {
        bail!("{reason}");
    }
    Ok(())
}

/// From now on, git in this process runs in `pins.work_tree` with these locations.
pub fn pin(pins: GitPins) {
    let mut pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner());
    pinned.retain(|other| other.work_tree != pins.work_tree);
    pinned.push(pins);
}

pub fn unpin(work_tree: &Path) {
    PINNED.lock().unwrap_or_else(|e| e.into_inner()).retain(|pins| pins.work_tree != work_tree);
}

/// Every pinned folder's record: the folders sandboxes work in, and so the git folders they can write.
pub fn pinned_all() -> Vec<GitPins> {
    PINNED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The pins of the innermost pinned folder holding `dir`, by its path as given or as it resolves.
pub fn pinned(dir: &Path) -> Option<GitPins> {
    let pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner());
    if pinned.is_empty() {
        return None;
    }
    let real = std::fs::canonicalize(dir).ok();
    pinned
        .iter()
        .filter(|pins| {
            dir.starts_with(&pins.work_tree) || real.as_ref().is_some_and(|r| r.starts_with(&pins.work_tree))
        })
        .max_by_key(|pins| pins.work_tree.components().count())
        .cloned()
}

/// Where git finds `dir`'s repository now, read from the folder itself, never from a record:
/// for [`pin`] before a sandbox can write there, or to check a record against. Refuses layouts
/// that already point where `git worktree add` never would, and repositories with
/// `extensions.worktreeConfig`. Discovery reads the layout before starting repository Git.
pub fn resolve_pins(dir: &Path) -> Result<GitPins> {
    ensure_git_allowed(dir)?;
    let pins = discover(dir)?;
    if let Some(common) = &pins.common_dir {
        check_worktree_config(common)?;
    }
    Ok(pins)
}

/// Discover without asking Git to open a checkout that has not yet been checked.
fn discover(dir: &Path) -> Result<GitPins> {
    let real = dir.canonicalize()?;
    let Some(top) = real.ancestors().find(|top| top.join(".git").symlink_metadata().is_ok()) else {
        return Ok(GitPins { work_tree: real, git_dir: None, common_dir: None });
    };
    let dot_git = top.join(".git");
    let (git_dir, common) = if dot_git.symlink_metadata()?.is_dir() {
        ensure!(
            dot_git.join("commondir").symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "unexpected commondir in {}",
            dot_git.display()
        );
        (dot_git.clone(), dot_git)
    } else {
        let text = read_regular_file(&dot_git, 4096)?;
        let git_dir = top.join(text.trim_end().strip_prefix("gitdir: ").context("invalid gitdir")?).canonicalize()?;
        let common = git_dir
            .parent()
            .filter(|p| p.file_name().is_some_and(|n| n == "worktrees"))
            .and_then(Path::parent)
            .context("not a linked worktree admin directory")?
            .to_owned();
        ensure!(!common.starts_with(top) && !in_writable_git_folder(&common), "unexpected linked worktree location");
        check_admin_folder(&git_dir)?;
        let back = read_regular_file(&git_dir.join("gitdir"), 4096)?;
        let recorded = read_regular_file(&git_dir.join("commondir"), 4096)?;
        ensure!(
            git_dir.join(back.trim_end()).canonicalize()? == dot_git
                && git_dir.join(recorded.trim_end()).canonicalize()? == common,
            "linked worktree pointers do not match"
        );
        (git_dir, common)
    };
    ensure!(!in_writable_git_folder(&common), "repository inside writable git metadata");
    Ok(GitPins { work_tree: top.to_owned(), git_dir: Some(git_dir), common_dir: Some(common) })
}

/// Whether `dir` lies in the objects, refs, logs or worktrees of another git folder: sandboxes
/// write there, and git never puts a repository there.
fn in_writable_git_folder(dir: &Path) -> bool {
    dir.ancestors().skip(1).any(|ancestor| {
        ancestor
            .file_name()
            .is_some_and(|name| ["objects", "refs", "logs", "worktrees"].contains(&&*name.to_string_lossy()))
            && ancestor.parent().is_some_and(|parent| parent.join("HEAD").is_file())
    })
}

/// With `extensions.worktreeConfig`, git reads `config.worktree` in a worktree's own git folder,
/// which its sandbox can write, as repository config on this machine.
pub fn check_worktree_config(common: &Path) -> Result<()> {
    host::check_sandbox_config(common)
}

/// The worktree root containing `dir`, or `None` outside a git repository.
pub fn worktree_root(dir: &Path) -> Option<PathBuf> {
    Some(PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).ok()?.trim()))
}

/// The worktree containing `dir`, or `None` outside a git repository.
pub fn worktree_of(dir: &Path) -> Option<Worktree> {
    let root = worktree_root(dir)?;
    // symbolic-ref also works before the first commit, unlike rev-parse --abbrev-ref HEAD.
    let branch = git(dir, &["symbolic-ref", "-q", "HEAD"])
        .ok()
        .and_then(|b| b.trim().strip_prefix("refs/heads/").map(str::to_string));
    Some(Worktree { root, branch })
}

/// Whether `repo` may have linked worktrees besides its main checkout. A standard main checkout
/// whose `.git/worktrees` directory is absent or empty has none, avoiding spawning git.
pub fn has_linked_worktrees(repo: &Path) -> bool {
    let dot_git = repo.join(".git");
    if !dot_git.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return true;
    }
    std::fs::read_dir(dot_git.join("worktrees")).ok().is_some_and(|mut entries| entries.next().is_some())
}

/// The worktrees of `repo`'s repository as git lists them, the main checkout first, each marked
/// [`WorktreeEntry::trusted`] or not. Git lists a linked worktree at the folder its
/// `<common>/worktrees/<id>/gitdir` names, a file a sandbox in that worktree can write.
pub fn list_worktrees(repo: &Path) -> Result<Vec<WorktreeEntry>> {
    let out = git(repo, &["worktree", "list", "--porcelain"])?;
    let common = common_dir(repo)?;
    let mut entries: Vec<(WorktreeEntry, bool)> = Vec::new();
    let mut current: Option<(WorktreeEntry, bool)> = None;
    let mut main = true;
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            entries.extend(current.take());
            current = Some((WorktreeEntry { path: PathBuf::from(path), branch: None, trusted: false }, main));
            main = false;
        } else if let Some(branch) = line.strip_prefix("branch ")
            && let Some((entry, _)) = current.as_mut()
        {
            entry.branch = Some(branch.trim_start_matches("refs/heads/").to_string());
        } else if line == "bare" {
            current = None;
        }
    }
    entries.extend(current);
    let pinned = PINNED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let reals: Vec<Option<PathBuf>> = entries.iter().map(|(entry, _)| entry.path.canonicalize().ok()).collect();
    Ok(entries
        .into_iter()
        .zip(&reals)
        .map(|((mut entry, main), real)| {
            // Two entries for one folder: one names it from another worktree's files. Git names
            // the main checkout from the common dir, never from a worktree's files.
            let once = main || reals.iter().filter(|other| *other == real).count() == 1;
            entry.trusted =
                once && real.as_ref().is_some_and(|real| listed_as_made(&entry.path, real, main, &common, &pinned));
            entry
        })
        .collect())
}

/// Whether a listed worktree is where its repository's files say, as git made it: the folder
/// ATOMICS pinned for a sandbox of this repository, or else one whose `.git` names one of the
/// repository's worktree folders, which names it back. The main checkout's `.git` is the
/// common dir. Folders inside a pinned git dir or common dir never are.
fn listed_as_made(path: &Path, real: &Path, main: bool, common: &Path, pinned: &[GitPins]) -> bool {
    if git_folders(pinned).any(|folder| path.starts_with(folder) || real.starts_with(folder)) {
        return false;
    }
    let innermost = pinned
        .iter()
        .filter(|pins| real.starts_with(&pins.work_tree))
        .max_by_key(|pins| pins.work_tree.components().count());
    if let Some(pins) = innermost {
        return pins.work_tree == real
            && pins.common_dir.as_deref() == Some(common)
            && (pins.git_dir.as_deref() == Some(common)) == main;
    }
    let dot_git = real.join(".git");
    if main {
        return dot_git.is_dir() && dot_git.canonicalize().is_ok_and(|git_dir| git_dir == common);
    }
    let Some(git_dir) = read_regular_file(&dot_git, 4096)
        .ok()
        .and_then(|text| text.trim().strip_prefix("gitdir: ").and_then(|to| real.join(to).canonicalize().ok()))
    else {
        return false;
    };
    git_dir.parent() == Some(common.join("worktrees").as_path())
        && read_regular_file(&git_dir.join("gitdir"), 4096)
            .is_ok_and(|back| git_dir.join(back.trim()).canonicalize().ok() == dot_git.canonicalize().ok())
}

/// The main checkout of `dir`'s repository, which `git worktree list` names first: its common
/// dir's folder. Unlike the list, it needs no worktree's files, which a sandbox can write.
pub fn main_checkout(dir: &Path) -> Result<PathBuf> {
    let common = common_dir(dir)?;
    match common.parent() {
        Some(main) if common.file_name().is_some_and(|name| name == ".git") => Ok(main.to_path_buf()),
        // A bare repository: the first checkout listed stands in for one.
        _ => list_worktrees(dir)?.into_iter().next().map(|entry| entry.path).context("no main checkout"),
    }
}

/// The merge-base with the first of `base_ref` and the usual fallbacks that exists.
pub fn merge_base(root: &Path, base_ref: &str) -> Result<(String, String)> {
    ensure_git_allowed(root)?;
    locate(root)?;
    let candidates = [base_ref, "origin/main", "main", "origin/master", "master"];
    for candidate in candidates {
        let Ok(candidate) = qualify_ref(root, candidate) else { continue };
        if let Ok(out) = git(root, &["merge-base", "--", &candidate, "HEAD"]) {
            return Ok((candidate, out.trim().to_string()));
        }
    }
    // A repository without commits (or without any main) shows everything as new.
    if git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
        return Ok(("(no commits)".to_string(), EMPTY_TREE.to_string()));
    }
    bail!("no merge-base with {base_ref} (or main/master) in {}", root.display())
}

/// Git's well-known id of the empty tree.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Everything this worktree changes relative to where it branched off `base_ref`:
/// commits, staged and unstaged edits, and untracked files. With `untracked_budget`,
/// untracked content beyond that many bytes is counted but left out. A full commit id anchors
/// the comparison to that exact commit, rather than a merge-base or a fallback branch.
pub fn diff_against_base(root: &Path, base_ref: &str, untracked_budget: Option<u64>) -> Result<WorktreeDiff> {
    diff_against_base_path(root, base_ref, untracked_budget, None)
}

/// A fresh bounded preview starting at a named file/folder, including files beyond the board preview.
pub fn diff_against_base_path(
    root: &Path,
    base_ref: &str,
    untracked_budget: Option<u64>,
    path: Option<&str>,
) -> Result<WorktreeDiff> {
    Ok(diff_file_page(root, base_ref, untracked_budget, path, 0, crate::diff::MAX_PREVIEW_FILES)?.0)
}

/// Collect a window of changed names directly from Git. Tracked changes precede
/// untracked additions; offsets refer to that same order on every request.
pub fn diff_file_page(
    root: &Path,
    base_ref: &str,
    untracked_budget: Option<u64>,
    path: Option<&str>,
    offset: usize,
    count: usize,
) -> Result<(WorktreeDiff, Option<usize>)> {
    use crate::diff::FileStatus;
    ensure!((1..=crate::control::MAX_DIFF_FILES).contains(&count), "invalid diff page size");
    let path = path.map(|p| p.trim_end_matches('/')).filter(|p| !p.is_empty());
    ensure!(path.is_none_or(crate::folder::valid_path), "not a relative worktree path");
    let (resolved_ref, base) = if matches!(base_ref.len(), 40 | 64) && base_ref.bytes().all(|b| b.is_ascii_hexdigit()) {
        match commit_of(root, &format!("{base_ref}^{{commit}}"))? {
            Some(commit) => (base_ref.to_string(), commit),
            // An old task's starting object may have been pruned. Show the usual branch diff
            // rather than making the entire diff view unavailable.
            None => merge_base(root, "origin/main")?,
        }
    } else {
        merge_base(root, base_ref)?
    };
    let literal = path.map(|path| format!(":(literal){path}"));
    let mut args = vec!["diff", "--name-status", "--find-renames", "-z", &base, "--"];
    args.extend(literal.as_deref());
    let (mut files, remaining_skip, mut more) = name_page(root, &args, true, offset, count)?;
    let tracked = files.len();
    if !more {
        let mut args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
        args.extend(literal.as_deref());
        let (untracked, _, has_more) = name_page(root, &args, false, remaining_skip, count - tracked)?;
        files.extend(untracked);
        more = has_more;
    }
    let next = more.then(|| offset.saturating_add(count));
    let paths: Vec<_> = files[..tracked]
        .iter()
        .flat_map(|file| file.old_path.iter().chain(&file.new_path))
        .map(|path| format!(":(literal){path}"))
        .collect();
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--text",
        "--find-renames",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        &base,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    let limit = crate::diff::MAX_PREVIEW_BYTES;
    let mut bytes = Vec::new();
    if tracked > 0 {
        let output = output_limited(command(root, &args)?, &args, None, quick(), limit + 1)?;
        ensure!(output.status.success(), "git diff failed: {}", String::from_utf8_lossy(&output.stderr));
        bytes = output.stdout;
    }
    let partial = bytes.len() > limit;
    let patch = String::from_utf8_lossy(&bytes[..bytes.len().min(limit)]);
    // Cut on a complete line; parsing and word emphasis never see an enormous line or hunk.
    let mut shown = String::new();
    let mut cut = partial;
    for (i, line) in patch.lines().enumerate() {
        if i >= crate::diff::MAX_PREVIEW_LINES {
            cut = true;
            break;
        }
        let end = line.floor_char_boundary(crate::diff::MAX_LINE_BYTES);
        cut |= end < line.len();
        shown.push_str(&line[..end]);
        shown.push('\n');
    }
    let mut previews: HashMap<_, _> = parse_unified(&shown).into_iter().map(|f| (f.path().to_owned(), f)).collect();
    for file in &mut files[..tracked] {
        if let Some(mut preview) = previews.remove(file.path()) {
            if preview.hunks.iter().flat_map(|h| &h.lines).any(|line| line.text.contains('\0')) {
                preview.binary = true;
                preview.hunks.clear();
            }
            *file = preview;
        } else {
            cut = true;
        }
    }
    let budget = untracked_budget.unwrap_or(limit as u64).min(limit as u64);
    let mut kept = 0;
    files.retain_mut(|file| {
        if file.status != FileStatus::Untracked {
            return true;
        }
        let path = file.path();
        let (len, content) = match read_worktree_file_prefix(root, path, MAX_UNTRACKED_BYTES) {
            Some(WorktreeFile::Link(target)) => (target.len() as u64, Some(target.into_bytes())),
            Some(WorktreeFile::File { len, bytes }) => (len, bytes),
            None => return false,
        };
        match content {
            Some(bytes) if !bytes[..bytes.len().min(8000)].contains(&0) => {
                let text = String::from_utf8_lossy(&bytes);
                cut |= len > bytes.len() as u64;
                if len > budget - kept {
                    file.omitted = text.lines().count();
                    cut = true;
                } else {
                    kept += len;
                    *file = FileDiff::untracked(path.to_string(), &text);
                }
            }
            _ => file.binary = true,
        }
        true
    });
    files.sort_by(|a, b| a.path().cmp(b.path()));
    let mut diff = WorktreeDiff { base_ref: resolved_ref, base, files, partial: cut || more || offset != 0 };
    diff.bound_page_content();
    Ok((diff, next))
}

/// Skip records on the pipe. Only a single record, one page and the pipe buffers are resident.
fn name_page(
    root: &Path,
    args: &[&str],
    tracked: bool,
    skip: usize,
    count: usize,
) -> Result<(Vec<FileDiff>, usize, bool)> {
    use crate::diff::FileStatus;
    use std::io::{BufRead, Read};
    let (status, result, stderr) =
        collect_output(&mut command(root, args)?, args, None, quick(), move |mut stream| {
            let mut record = Vec::new();
            let mut field = || -> Result<Option<String>> {
                record.clear();
                if (&mut stream).take(64 * 1024).read_until(0, &mut record)? == 0 {
                    return Ok(None);
                }
                ensure!(record.pop() == Some(0), "incomplete Git filename record");
                Ok(Some(String::from_utf8(record.clone()).context("non-UTF-8 path in diff")?))
            };
            let mut files = Vec::new();
            let mut skip = skip;
            while let Some(first) = field()? {
                if skip == 0 && files.len() == count {
                    return Ok(((files, 0, true), true));
                }
                let (status, old_path, new_path) = if tracked {
                    let name = field()?.context("missing filename")?;
                    match first.as_bytes().first() {
                        Some(b'R') => {
                            (FileStatus::Renamed, Some(name), Some(field()?.context("missing renamed path")?))
                        }
                        Some(b'D') => (FileStatus::Deleted, Some(name), None),
                        Some(b'A') => (FileStatus::Added, None, Some(name)),
                        _ => (FileStatus::Modified, Some(name.clone()), Some(name)),
                    }
                } else {
                    (FileStatus::Untracked, None, Some(first))
                };
                if skip > 0 {
                    skip -= 1;
                } else {
                    files.push(FileDiff { status, old_path, new_path, binary: false, hunks: Vec::new(), omitted: 0 });
                }
            }
            Ok(((files, skip, false), false))
        })?;
    ensure!(status.success(), "git filename listing failed: {}", String::from_utf8_lossy(&stderr));
    Ok(result)
}

/// A file in a worktree, as git sees it.
#[derive(Debug, PartialEq, Eq)]
pub enum WorktreeFile {
    /// A symbolic link, shown as its target path the way git diffs one.
    Link(String),
    /// A regular file of `len` bytes; `None` when it is longer than the limit it was read with.
    File { len: u64, bytes: Option<Vec<u8>> },
}

/// Reads `path` in the worktree at `root` without following a symbolic link anywhere below
/// `root`, as git does: a sandbox can point one at any file on this machine. `None` for what
/// git would not show as a file there: a folder, a special file, or a path through a link.
pub fn read_worktree_file(root: &Path, path: &str, limit: u64) -> Option<WorktreeFile> {
    read_worktree_file_bounded(root, path, limit, false)
}

/// Read at most `limit` bytes, including the start of a larger file, with the same link checks.
pub fn read_worktree_file_prefix(root: &Path, path: &str, limit: u64) -> Option<WorktreeFile> {
    read_worktree_file_bounded(root, path, limit, true)
}

fn read_worktree_file_bounded(root: &Path, path: &str, limit: u64, prefix: bool) -> Option<WorktreeFile> {
    use std::io::Read;
    let file = match staging::entry(&staging::open_root(root).ok()?, Path::new(path)).ok()? {
        staging::Entry::File(file) => file,
        staging::Entry::Link(target) => return Some(WorktreeFile::Link(String::from_utf8_lossy(&target).into())),
        staging::Entry::Missing => return None,
    };
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let bytes = ((prefix || meta.len() <= limit) && file.take(limit).read_to_end(&mut bytes).is_ok()).then_some(bytes);
    Some(WorktreeFile::File { len: meta.len(), bytes })
}

/// The tracked files of a worktree. Untracked files only appear through the diff,
/// which keeps local clutter (logs, screenshots, scratch notes) out of the explorer.
pub fn list_files(root: &Path) -> Result<Vec<String>> {
    let out = git(root, &["ls-files", "-z", "--cached"])?;
    let mut files: Vec<String> = out.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// The index file of the worktree at `root`; linked worktrees have their own. It is
/// rewritten whenever the tracked files change.
pub fn index_file(root: &Path) -> Result<PathBuf> {
    Ok(root.join(git(root, &["rev-parse", "--git-path", "index"])?.trim()))
}

/// What decides whether a worktree can go: uncommitted work, whether its branch is
/// merged or its remote branch was deleted (a completed PR), and its last commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeHealth {
    pub path: PathBuf,
    pub branch: Option<String>,
    /// Folder no longer exists; `git worktree prune` drops it.
    pub missing: bool,
    /// Listed from files that do not lead back to it as git made them (see
    /// [`WorktreeEntry::trusted`]): git does not run in it, so it is never removed.
    pub untrusted: bool,
    pub dirty_files: usize,
    pub merged: bool,
    pub upstream_gone: bool,
    pub last_commit: Option<String>,
}

impl WorktreeHealth {
    /// Clean, and its work is in main (merged, or the PR branch was deleted).
    pub fn is_safe_to_remove(&self) -> bool {
        !self.missing && !self.untrusted && self.dirty_files == 0 && (self.merged || self.upstream_gone)
    }
}

/// Health of every linked worktree of `repo` (the main checkout is left out).
pub fn worktree_health(repo: &Path, base_ref: &str) -> Result<Vec<WorktreeHealth>> {
    let (resolved, _) = merge_base(repo, base_ref)?;
    let merged: std::collections::HashSet<String> =
        git(repo, &["branch", "--format=%(refname)", "--merged", &resolved])?
            .lines()
            .filter_map(|name| name.strip_prefix("refs/heads/").map(str::to_string))
            .collect();
    let mut gone = std::collections::HashSet::new();
    let mut dates = std::collections::HashMap::new();
    for line in git(
        repo,
        &["for-each-ref", "--format=%(refname)%09%(upstream:track)%09%(committerdate:relative)", "refs/heads/"],
    )?
    .lines()
    {
        let mut parts = line.split('\t');
        let (Some(name), Some(track), Some(date)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Some(name) = name.strip_prefix("refs/heads/") else { continue };
        if track.contains("gone") {
            gone.insert(name.to_string());
        }
        dates.insert(name.to_string(), date.to_string());
    }
    let mut out = Vec::new();
    for entry in list_worktrees(repo)?.into_iter().skip(1) {
        let missing = !entry.path.is_dir();
        let (untrusted, dirty_files) = if missing || !entry.trusted {
            (!missing, 0)
        } else {
            match git(&entry.path, &["status", "--porcelain", "--untracked-files=normal"]) {
                Ok(status) => (false, status.lines().count()),
                Err(_) => (true, 0),
            }
        };
        let branch = entry.branch.clone();
        let is = |set: &std::collections::HashSet<String>| branch.as_ref().is_some_and(|b| set.contains(b));
        out.push(WorktreeHealth {
            missing,
            untrusted,
            dirty_files,
            merged: is(&merged),
            upstream_gone: is(&gone),
            last_commit: branch.as_ref().and_then(|b| dates.get(b).cloned()),
            branch,
            path: entry.path,
        });
    }
    Ok(out)
}

/// Removes a worktree without forcing (git refuses when it has uncommitted work),
/// and with `delete_branch` its branch, only when git considers it merged.
pub fn remove_worktree(repo: &Path, path: &Path, branch: Option<&str>, delete_branch: bool) -> Result<()> {
    let path_text = path.to_string_lossy();
    if path.exists() {
        let real = path.canonicalize()?;
        ensure!(
            list_worktrees(repo)?
                .iter()
                .any(|entry| entry.trusted && entry.path.canonicalize().ok().as_ref() == Some(&real)),
            "'{path_text}' is not listed as a worktree git made for {}",
            repo.display()
        );
    }
    let identity_pins = if path.exists() {
        Some(match pinned(path) {
            Some(pins) => pins,
            None => resolve_pins(path)?,
        })
    } else {
        pinned(path)
    };
    if let Some(pins) = identity_pins.as_ref().filter(|_| path.exists()) {
        // `worktree remove` checks for changes with a git of its own, which follows the worktree's
        // .git file and commondir. Check with the pinned locations, as strictly, then force.
        ensure!(
            git(path, &["status", "--porcelain"])?.trim().is_empty(),
            "'{path_text}' contains modified or untracked files"
        );
        let submodule =
            git(path, &["ls-files", "--stage", "-z"])?.split('\0').any(|entry| entry.starts_with("160000 "));
        ensure!(!submodule, "'{path_text}' contains submodules, which worktree removal leaves to you");
        let git_dir = pins.git_dir.as_ref().context("worktree has no pinned git directory")?;
        let common = pins.common_dir.as_ref().context("worktree has no pinned common directory")?;
        ensure!(git_dir != common, "the main checkout cannot be removed");
        ensure!(!git_dir.join("locked").exists(), "'{path_text}' is locked");
        // Git validates both directions even with --force. Replace files by rename so a
        // sandbox-created symlink cannot redirect these writes to a host file. The
        // recorded locations are trusted; neither .git nor commondir is rediscovered.
        replace_git_file(&pins.work_tree.join(".git"), &format!("gitdir: {}\n", git_dir.display()))?;
        replace_git_file(&git_dir.join("commondir"), &format!("{}\n", common.display()))?;
        replace_git_file(&git_dir.join("gitdir"), &format!("{}\n", pins.work_tree.join(".git").display()))?;
        git(repo, &["worktree", "remove", "--force", &path_text])?;
    } else {
        git(repo, &["worktree", "remove", &path_text])?;
    }
    if let Some(pins) = identity_pins {
        crate::identity::remove_worktree_identity(repo, &pins)?;
    }
    if delete_branch && let Some(branch) = branch {
        git(repo, &["branch", "-d", "--", branch])?;
    }
    Ok(())
}

fn replace_git_file(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    let mut temporary = tempfile::NamedTempFile::new_in(path.parent().context("git file has no parent")?)?;
    temporary.write_all(contents.as_bytes())?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// The first of `base_ref` and the usual fallbacks that exists, so repositories
/// without an `origin` (or without `main`) still work.
pub fn resolve_base(repo: &Path, base_ref: &str) -> Result<String> {
    ensure_git_allowed(repo)?;
    locate(repo)?;
    for candidate in [base_ref, "origin/main", "main", "origin/master", "master"] {
        let Ok(candidate) = qualify_ref(repo, candidate) else { continue };
        if commit_of(repo, &format!("{candidate}^{{commit}}"))?.is_some() {
            return Ok(candidate);
        }
    }
    bail!("none of {base_ref}, main or master exists in {}", repo.display())
}

/// Interpret configured names in an explicit namespace, never Git's tag-first DWIM order.
/// Remote names come from host config. Tags outside that namespace may be named explicitly.
pub fn qualify_ref(repo: &Path, revision: &str) -> Result<String> {
    let end = revision.find(['^', '~']).unwrap_or(revision.len());
    let (name, suffix) = revision.split_at(end);
    ensure!(!name.is_empty() && !name.starts_with('-'), "invalid revision {revision:?}");
    if name.starts_with("refs/") || ["HEAD", "MERGE_HEAD", "FETCH_HEAD"].contains(&name) {
        return Ok(revision.into());
    }
    let remote = name.split_once('/').map(|(remote, _)| remote);
    let is_remote = remote == Some("origin")
        || match remote {
            Some(remote) => git(repo, &["remote"])?.lines().any(|known| known == remote),
            None => false,
        };
    if is_remote {
        return Ok(format!("refs/remotes/{name}{suffix}"));
    }
    if branch_ref_exists(repo, name)? {
        return Ok(format!("refs/heads/{name}{suffix}"));
    }
    if matches!(name.len(), 40 | 64) && name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(revision.into());
    }
    if name.len() >= 4 && name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let objects = git(repo, &["rev-parse", &format!("--disambiguate={name}")])?;
        let objects: Vec<_> = objects.lines().collect();
        ensure!(objects.len() == 1, "object prefix {name} is missing or ambiguous");
        return Ok(format!("{}{suffix}", objects[0]));
    }
    Ok(format!("refs/heads/{name}{suffix}"))
}

// Callers comparing immutable object IDs must not let an all-hex branch replace a full OID.
fn qualify_revision(repo: &Path, revision: &str) -> Result<String> {
    let name = revision.split(['^', '~']).next().unwrap_or(revision);
    if matches!(name.len(), 40 | 64) && name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(revision.into())
    } else {
        qualify_ref(repo, revision)
    }
}

/// Refuses branch names ATOMICS must never create or merge into: invalid ones, ones git
/// would read as options, and the base branch (main, master or `base_ref`'s branch).
pub fn check_branch_name(repo: &Path, branch: &str, base_ref: &str) -> Result<()> {
    // Validate a literal ref name: --branch expands @{-n} by reading the HEAD log,
    // which a sandbox can replace with a FIFO, even during UI branch allocation.
    if branch.starts_with('-') || branch == "HEAD" || !valid_ref_name(repo, &format!("refs/heads/{branch}")) {
        bail!("{branch:?} is not a valid branch name");
    }
    let base = qualify_ref(repo, base_ref)?;
    let base = match base.strip_prefix("refs/remotes/") {
        Some(remote) => remote.split_once('/').map_or(remote, |(_, branch)| branch),
        None => base.strip_prefix("refs/heads/").unwrap_or(&base),
    };
    if ["main", "master", base].contains(&branch) {
        bail!("{branch} is the base branch; tasks and plans use branches of their own");
    }
    Ok(())
}

/// Whether git accepts `name` as a ref name. Its rules are git's, not the repository's, so a name git accepted is not
/// asked again: approving and dispatching a plan check every task's branch, under the lock the window waits on.
fn valid_ref_name(repo: &Path, name: &str) -> bool {
    static ACCEPTED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    // Generated task refs use only these characters. No empty components, dots,
    // escapes or revision syntax. Keep Git as the authority for all other names.
    if name.starts_with("refs/heads/")
        && name
            .split('/')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    {
        return ensure_git_allowed(repo).is_ok();
    }
    // A folder git is refused in still refuses, as running git there would.
    if ACCEPTED.lock().unwrap_or_else(|e| e.into_inner()).contains(name) {
        return ensure_git_allowed(repo).is_ok();
    }
    let valid = git(repo, &["check-ref-format", name]).is_ok();
    if valid {
        ACCEPTED.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string());
    }
    valid
}

/// A plan may reuse its existing local integration branch as its base. Callers must also
/// establish plan ownership; task branches and new integration branches keep the base guard.
pub fn check_integration_branch(repo: &Path, branch: &str, base_ref: &str) -> Result<()> {
    // Keep literal-name validation and main/master protection even for an existing ref.
    check_branch_name(repo, branch, "main")?;
    let reference = format!("refs/heads/{branch}");
    if qualify_ref(repo, base_ref)? == reference && branch_ref_exists(repo, branch)? {
        ensure!(
            git(repo, &["symbolic-ref", "--quiet", &reference]).is_err(),
            "integration base must be a direct local branch"
        );
        return Ok(());
    }
    check_branch_name(repo, branch, base_ref)
}

/// Where new work in a repository starts, from [`fresh_base`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshBase {
    /// The ref to branch from: fetched just now when it could be.
    pub base: String,
    /// Why it may be behind the remote: the fetch failed, so it is as this machine last fetched it.
    pub warning: Option<String>,
}

/// How long a fetch of a repository's remote serves the next new worktree there: tasks dispatched
/// together fetch once.
const FETCHED_FOR: Duration = Duration::from_secs(15);

/// Where new work in `repo` starts. Explicit remote refs are fetched first; local refs stay local:
/// - `base_ref` naming a remote-tracking branch (`origin/main`, `origin/develop`): that branch, as the
///   remote has it now;
/// - a local branch (`main`, `master`, or a plan integration branch): that exact local ref;
/// - anything else (another local branch, a tag, a commit), or a repository without a remote: `base_ref`
///   as it is.
///
/// A fetch that fails (offline, missing credentials) does not stop the work: `base_ref` is used as this
/// machine has it, with a warning saying so.
pub fn fresh_base(repo: &Path, base_ref: &str) -> FreshBase {
    fresh_base_with_fetch(repo, base_ref, |remote| git(repo, &["fetch", "--quiet", remote]).map(drop))
}

pub fn fresh_base_with_fetch(repo: &Path, base_ref: &str, fetch: impl FnOnce(&str) -> Result<()>) -> FreshBase {
    let unchanged = |warning: Option<String>| FreshBase { base: base_ref.to_string(), warning };
    let Ok(remotes) = git(repo, &["remote"]) else { return unchanged(None) };
    let remotes: Vec<&str> = remotes.lines().map(str::trim).filter(|r| !r.is_empty()).collect();
    let configured = base_ref.strip_prefix("refs/remotes/").unwrap_or(base_ref);
    let named = configured.split_once('/').filter(|(remote, _)| remotes.contains(remote)).map(|(remote, _)| remote);
    let (remote, explicit) = match named {
        Some(remote) => (remote, Some(configured)),
        None => return unchanged(None),
    };
    if let Err(error) = fetch_remote(repo, remote, fetch) {
        let first = format!("{error:#}").lines().next().unwrap_or_default().to_string();
        return unchanged(Some(format!(
            "could not fetch {remote} ({first}); started from {base_ref} as this machine last fetched it, which may be \
             behind {remote}"
        )));
    }
    let exists = |name: &str| commit_of(repo, &format!("refs/remotes/{name}")).is_ok_and(|c| c.is_some());
    if let Some(explicit) = explicit.filter(|name| exists(name)) {
        return FreshBase { base: explicit.to_string(), warning: None };
    }
    let head = git(repo, &["symbolic-ref", "--quiet", &format!("refs/remotes/{remote}/HEAD")])
        .ok()
        .and_then(|target| target.trim().strip_prefix("refs/remotes/").map(str::to_string));
    let fallback = [format!("{remote}/main"), format!("{remote}/master")];
    match head.into_iter().chain(fallback).find(|name| exists(name)) {
        Some(base) => FreshBase { base, warning: None },
        None => unchanged(Some(format!(
            "{remote} has no default branch here ({remote}/HEAD, {remote}/main or {remote}/master); started from \
             {base_ref}"
        ))),
    }
}

/// `git fetch <remote>`, once per repository at a time; a fetch that succeeded within [`FETCHED_FOR`]
/// serves again.
fn fetch_remote(repo: &Path, remote: &str, fetch: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    /// When a repository's remote was last fetched, held while it is fetched again.
    type LastFetch = Arc<Mutex<Option<Instant>>>;
    static FETCHED: LazyLock<Mutex<HashMap<(PathBuf, String), LastFetch>>> = LazyLock::new(Mutex::default);
    let key = (common_dir(repo)?, remote.to_string());
    let entry = FETCHED.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_default().clone();
    let mut last = entry.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|at| at.elapsed() < FETCHED_FOR) {
        return Ok(());
    }
    fetch(remote)?;
    *last = Some(Instant::now());
    Ok(())
}

/// Creates `branch` from `base_ref` (or its fallback) in a new worktree at `path`.
pub fn add_worktree(repo: &Path, path: &Path, branch: &str, base_ref: &str) -> Result<()> {
    let lock = worktree_lock(repo)?;
    let _turn = lock.lock().unwrap_or_else(|e| e.into_inner());
    add_worktree_unlocked(repo, path, branch, base_ref)
}

/// Canonical repository identity shared by its main checkout and linked worktrees.
pub fn common_dir(repo: &Path) -> Result<PathBuf> {
    ensure_git_allowed(repo)?;
    let locations = match locate(repo)? {
        Some(pins) => pins,
        None => discover(repo)?,
    };
    locations.common_dir.context("not a git repository")
}

/// Whether a loose ref exists, refusing links, FIFOs and non-directory parents without reading it.
fn loose_ref_exists(common: &Path, name: &str) -> Result<bool> {
    let parts: Vec<_> = name.split('/').collect();
    ensure!(parts.iter().all(|part| !part.is_empty() && *part != "." && *part != ".."), "invalid ref {name}");
    let mut path = common.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        path.push(part);
        let metadata = match path.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error).with_context(|| format!("checking {}", path.display())),
        };
        ensure!(
            if index + 1 == parts.len() { metadata.is_file() } else { metadata.is_dir() },
            "{} is not a regular ref file or directory",
            path.display()
        );
    }
    Ok(true)
}

/// Branch-name occupancy for allocation. This never opens an object or reflog: git's actual
/// ref/commit verification happens on the worktree worker, not while dispatch holds the UI lock.
pub fn branch_ref_exists(repo: &Path, branch: &str) -> Result<bool> {
    let name = format!("refs/heads/{branch}");
    let common = common_dir(repo)?;
    if loose_ref_exists(&common, &name)? {
        return Ok(true);
    }
    let packed = match read_regular_file(&common.join("packed-refs"), 16 * 1024 * 1024) {
        Ok(packed) => packed,
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    Ok(packed.lines().any(|line| line.split_once(' ').is_some_and(|(_, candidate)| candidate == name)))
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn worktree_lock_for_test(repo: &Path) -> Result<Arc<Mutex<()>>> {
    worktree_lock(repo)
}

fn worktree_lock(repo: &Path) -> Result<Arc<Mutex<()>>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);
    let common = common_dir(repo)?;
    let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    Ok(locks.entry(common).or_default().clone())
}

/// Checks `branch` out at `path`, creating it at `base_ref`'s commit. A branch that already exists
/// there, as one a failed attempt of an older ATOMICS left, is used as it is; one elsewhere is
/// refused. When git fails, as when a filter or hook it runs is missing, what this attempt made goes
/// again: the worktree git registered in a folder that was not there before, and the branch while it
/// still points at the base. So the next attempt starts as this one did.
fn add_worktree_unlocked(repo: &Path, path: &Path, branch: &str, base_ref: &str) -> Result<()> {
    check_branch_name(repo, branch, base_ref)?;
    let base = resolve_base(repo, base_ref)?;
    let commit = commit_of(repo, &format!("{base}^{{commit}}"))?.with_context(|| format!("{base} names no commit"))?;
    let reference = format!("refs/heads/{branch}");
    let existing = commit_of(repo, &reference)?;
    if let Some(existing) = &existing {
        ensure!(
            *existing == commit,
            "branch {branch} already exists at {}, not at {base}; delete or rename it to start from {base}",
            &existing[..existing.len().min(12)]
        );
    }
    let path_text = path.to_string_lossy();
    // Whatever was there already, such as another worktree with work in it, is never removed.
    let fresh = path.symlink_metadata().is_err();
    let added = match existing {
        Some(_) => git(repo, &["worktree", "add", "--no-track", "-B", branch, "--", &path_text, &reference]),
        None => git(repo, &["worktree", "add", "--no-track", "-b", branch, "--", &path_text, &commit]),
    };
    let Err(error) = added else { return Ok(()) };
    let mut undo = Vec::new();
    if fresh && let Err(problem) = remove_half_made_worktree(repo, path) {
        undo.push(format!("removing the worktree it began at {path_text}: {problem:#}"));
    }
    // Only the branch this attempt made, and only while it is where this attempt made it.
    if existing.is_none()
        && commit_of(repo, &reference).ok().flatten().as_deref() == Some(commit.as_str())
        && let Err(problem) = git(repo, &["update-ref", "-d", &reference, &commit])
    {
        undo.push(format!("deleting branch {branch}: {problem:#}"));
    }
    if undo.is_empty() {
        return Err(error);
    }
    bail!("{error:#}; cleaning up after it failed too: {}", undo.join("; "))
}

/// Unregisters the worktree a failed `git worktree add` registered at `path`, and removes what it
/// checked out there. Git cleans up after most failures itself, but not after one it was stopped
/// in, nor after a post-checkout hook that failed.
fn remove_half_made_worktree(repo: &Path, path: &Path) -> Result<()> {
    // Git records the folder's real path, which a folder it already removed no longer resolves to.
    let real = |path: &Path| {
        path.canonicalize().ok().or_else(|| Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?)))
    };
    let target = real(path);
    let registered = list_worktrees(repo)?
        .iter()
        .skip(1)
        .any(|entry| entry.path == path || (target.is_some() && real(&entry.path) == target));
    if registered {
        // Twice forced: git locks a worktree while it adds it, and a stopped add leaves the lock.
        git(repo, &["worktree", "remove", "--force", "--force", &path.to_string_lossy()])?;
    }
    Ok(())
}

/// Like `add_worktree`, but from `start` when given, which is created from
/// `base_ref` first if it does not exist yet.
pub fn add_worktree_from(repo: &Path, path: &Path, branch: &str, start: Option<&str>, base_ref: &str) -> Result<()> {
    let lock = worktree_lock(repo)?;
    let _turn = lock.lock().unwrap_or_else(|e| e.into_inner());
    match start {
        Some(start) => {
            ensure_integration_branch(repo, start, base_ref)?;
            add_worktree_unlocked(repo, path, branch, &format!("refs/heads/{start}"))
        }
        None => add_worktree_unlocked(repo, path, branch, base_ref),
    }
}

/// Best-effort cache warming, called on the worktree job before publishing it for launch.
/// The first worktree is Git's main checkout, even when `repo` is a linked worktree.
/// Existing destinations (including retries) are never overwritten.
pub fn warm_worktree(repo: &Path, worktree: &Path, folders: &[String]) -> bool {
    if folders.is_empty() {
        return false;
    }
    let Ok(main) = main_checkout(repo).and_then(|main| Ok(main.canonicalize()?)) else { return false };
    let mut warmed = false;
    for relative in expand_warm_folders(&main, folders) {
        let source = main.join(&relative);
        let destination = worktree.join(&relative);
        if !source.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            || !source.canonicalize().is_ok_and(|path| path.starts_with(&main))
            || destination.symlink_metadata().is_ok()
        {
            continue;
        }
        // Do not follow destination symlinks out of the new checkout.
        let mut parent = worktree.to_path_buf();
        let safe = relative.parent().unwrap().components().all(|part| {
            parent.push(part);
            !parent.symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink())
        });
        if safe && std::fs::create_dir_all(&parent).is_ok() {
            warmed |= clone_directory(&source, &destination);
        }
    }
    warmed
}

/// How many folder levels below the checkout `[worktrees] warm` patterns look; a deeper folder is
/// never matched. It bounds the walks `**` makes.
pub const MAX_WARM_DEPTH: usize = 8;
/// How many folders `[worktrees] warm` patterns match in all; later matches are left out.
pub const MAX_WARM_MATCHES: usize = 256;

/// Expand configured cache directories without walking through symlinks or Git metadata.
/// Paths remain relative so callers can apply them to a different worktree. A walk stops at
/// [`MAX_WARM_DEPTH`] and [`MAX_WARM_MATCHES`], and never descends into a folder it matched:
/// that folder is cloned or mounted whole.
pub fn expand_warm_folders(root: &Path, folders: &[String]) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    for folder in folders {
        let path = Path::new(folder);
        if path.as_os_str().is_empty()
            || !path.components().all(|part| matches!(part, std::path::Component::Normal(name) if name != ".git"))
        {
            continue;
        }
        let Some(parts) = path
            .iter()
            .map(|part| Pattern::new(&part.to_string_lossy()))
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()
        else {
            continue;
        };
        let mut found = Vec::new();
        let mut walk =
            WarmWalk { parts: &parts, budget: MAX_WARM_MATCHES - matches.len(), found: &mut found, truncated: false };
        walk.expand(root, Path::new(""), 0);
        let truncated = walk.truncated;
        found.sort();
        for path in found {
            if !matches.contains(&path) {
                matches.push(path);
            }
        }
        if truncated {
            eprintln!(
                "ATOMICS: [worktrees] warm matches more than {MAX_WARM_MATCHES} folders; the first {MAX_WARM_MATCHES} \
                 are warmed and the rest start cold"
            );
            break;
        }
    }
    matches
}

/// One pattern's walk: its components, the matches it may still add, and what it found.
struct WarmWalk<'a> {
    parts: &'a [Pattern],
    budget: usize,
    found: &'a mut Vec<PathBuf>,
    /// A match was left out for want of budget.
    truncated: bool,
}

impl WarmWalk<'_> {
    fn expand(&mut self, root: &Path, relative: &Path, index: usize) {
        if self.truncated {
            return;
        }
        if index == self.parts.len() {
            if relative.as_os_str().is_empty() || self.found.iter().any(|f| f == relative) {
                return;
            }
            if self.budget == 0 {
                self.truncated = true;
                return;
            }
            self.found.push(relative.to_path_buf());
            self.budget -= 1;
            return;
        }
        let any_depth = self.parts[index].as_str() == "**";
        if any_depth {
            self.expand(root, relative, index + 1);
        }
        if relative.components().count() >= MAX_WARM_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(root.join(relative)) else { return };
        let mut names: Vec<_> = entries
            .flatten()
            .filter(|entry| entry.file_name() != ".git" && entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.file_name())
            .collect();
        // In name order, so which folders a full walk keeps does not depend on the filesystem.
        names.sort();
        for name in names {
            if !any_depth && !self.parts[index].matches(&name.to_string_lossy()) {
                continue;
            }
            let child = relative.join(&name);
            // A matched folder is taken whole; nothing below it is a separate match.
            if self.found.iter().any(|f| child.starts_with(f)) {
                continue;
            }
            self.expand(root, &child, if any_depth { index } else { index + 1 });
        }
    }
}

/// GNU cp must fail rather than fall back to copying file data.
#[cfg(any(target_os = "linux", test))]
fn linux_clone_command(source: &Path, destination: &Path) -> Command {
    let mut command = Command::new("cp");
    command.args(["-a", "--reflink=always"]).arg(source).arg(destination);
    command
}

/// Clone regular files with the native clone-only API. Walk directories ourselves:
/// Darwin discourages passing directory hierarchies directly to clonefile(2).
/// Symlinks are recreated, never followed into other folders or filesystems.
#[cfg(target_os = "macos")]
fn clone_cache_contents(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let metadata = source.symlink_metadata()?;
    if metadata.is_dir() {
        std::fs::create_dir(destination)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            clone_cache_contents(&entry.path(), &destination.join(entry.file_name()))?;
        }
        std::fs::set_permissions(destination, metadata.permissions())
    } else if metadata.file_type().is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(source)?, destination)
    } else if metadata.is_file() {
        let source = CString::new(source.as_os_str().as_bytes())?;
        let destination = CString::new(destination.as_os_str().as_bytes())?;
        // SAFETY: both paths are valid, NUL-terminated strings, live for this call.
        // clonefile preserves file timestamps and has no full-copy fallback;
        // errors fail this cache folder open.
        if unsafe { libc::clonefile(source.as_ptr(), destination.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    } else {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "cache contains a special file"))
    }
}

#[cfg(target_os = "linux")]
fn clone_cache_contents(source: &Path, destination: &Path) -> std::io::Result<()> {
    // GNU cp recreates sockets/FIFOs even with --reflink=always. Match the
    // native macOS walker: cache warming must skip those trees entirely.
    check_cache_types(source)?;
    let status = linux_clone_command(source, destination)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() { Ok(()) } else { Err(std::io::Error::other("CoW clone failed")) }
}

#[cfg(target_os = "linux")]
fn check_cache_types(path: &Path) -> std::io::Result<()> {
    let kind = path.symlink_metadata()?.file_type();
    if kind.is_file() || kind.is_symlink() {
        return Ok(());
    }
    if !kind.is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "cache contains a special file"));
    }
    for entry in std::fs::read_dir(path)? {
        check_cache_types(&entry?.path())?;
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn clone_cache_contents(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no CoW clone support"))
}

fn clone_directory(source: &Path, destination: &Path) -> bool {
    clone_directory_with(source, destination, clone_cache_contents)
}

fn clone_directory_with(
    source: &Path,
    destination: &Path,
    clone: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> bool {
    if destination.symlink_metadata().is_ok() {
        return false;
    }
    // A failed clone can leave a partial tree. Stage beside the destination so only a
    // complete clone is published, and TempDir removes partial output without a retry.
    let Some(parent) = destination.parent() else { return false };
    let Ok(stage) = tempfile::Builder::new().prefix(".atomics-warm-").tempdir_in(parent) else { return false };
    let cloned = stage.path().join("cache");
    clone(source, &cloned).is_ok() && std::fs::rename(cloned, destination).is_ok()
}

/// Exercise the same clone operation on the repository/worktree filesystems, using
/// temporary directories only. Doctor calls this explicitly; launch has no extra probe.
pub fn probe_cache_clone(source_folder: &Path, destination_folder: &Path) -> Result<bool> {
    let source = tempfile::Builder::new().prefix(".atomics-cow-").tempdir_in(source_folder)?;
    std::fs::write(source.path().join("probe"), "copy-on-write probe")?;
    let destination = tempfile::Builder::new().prefix(".atomics-cow-").tempdir_in(destination_folder)?;
    Ok(clone_directory(source.path(), &destination.path().join("cache")))
}

pub fn branch_exists(repo: &Path, branch: &str) -> bool {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok()
}

/// Creates `branch` from `base_ref` (or its fallback) unless it exists.
pub fn ensure_branch(repo: &Path, branch: &str, base_ref: &str) -> Result<()> {
    check_branch_name(repo, branch, base_ref)?;
    if branch_exists(repo, branch) {
        return Ok(());
    }
    let base = resolve_base(repo, base_ref)?;
    git(repo, &["branch", "--no-track", "--", branch, &base]).map(|_| ())
}

fn ensure_integration_branch(repo: &Path, branch: &str, base_ref: &str) -> Result<()> {
    check_integration_branch(repo, branch, base_ref)?;
    if branch_exists(repo, branch) { Ok(()) } else { ensure_branch(repo, branch, base_ref) }
}

/// Commits everything uncommitted in `worktree` (ignored files stay out) with the
/// repository's own identity. False when there was nothing to commit.
pub fn commit_all(worktree: &Path, message: &str) -> Result<bool> {
    commit_all_with_identity(worktree, message, &crate::identity::Identity::default())
}

pub fn commit_all_with_identity(worktree: &Path, message: &str, identity: &crate::identity::Identity) -> Result<bool> {
    if git(worktree, &["status", "--porcelain"])?.trim().is_empty() {
        return Ok(false);
    }
    let tree = staging::stage(worktree, &["--all"])?;
    // Keep normal commit semantics (including merge parents and identity), with
    // the exact staged tree even if an editor stages something else meanwhile.
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    let args = ["read-tree", tree.trim()];
    let mut read = command(worktree, &args)?;
    read.env("GIT_INDEX_FILE", &index);
    run(read, &args, None, SLOW)?;
    let args = ["commit", "-q", "-m", message];
    let mut commit = command(worktree, &args)?;
    commit.env("GIT_INDEX_FILE", index);
    identity.validate().map_err(anyhow::Error::msg)?;
    crate::identity::apply_to_command(&mut commit, identity);
    run(commit, &args, None, SLOW)?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Merge {
    Merged,
    UpToDate,
    /// The merge was aborted; these files conflicted.
    Conflict(Vec<String>),
}

/// Merges `branch` into the branch checked out in `worktree`. A conflicting merge is
/// aborted, which leaves the worktree as it was.
pub fn merge(worktree: &Path, branch: &str) -> Result<Merge> {
    merge_with_identity(worktree, branch, &crate::identity::Identity::default())
}

fn git_with_identity(dir: &Path, args: &[&str], identity: &crate::identity::Identity) -> Result<String> {
    identity.validate().map_err(anyhow::Error::msg)?;
    let mut command = command(dir, args)?;
    crate::identity::apply_to_command(&mut command, identity);
    run(command, args, None, timeout(args))
}

pub fn merge_with_identity(worktree: &Path, branch: &str, identity: &crate::identity::Identity) -> Result<Merge> {
    let reference = if branch.starts_with("refs/heads/") { branch.to_string() } else { format!("refs/heads/{branch}") };
    merge_commit_with_identity(worktree, &reference, identity)
}

fn merge_commit_with_identity(worktree: &Path, reference: &str, identity: &crate::identity::Identity) -> Result<Merge> {
    if !git(worktree, &["status", "--porcelain", "--untracked-files=no"])?.trim().is_empty() {
        bail!("{} has uncommitted changes", worktree.display());
    }
    let head = git(worktree, &["rev-parse", "HEAD"])?;
    if let Err(err) = git_with_identity(worktree, &["merge", "--no-ff", "--no-edit", "--", reference], identity) {
        let conflicts: Vec<String> = git(worktree, &["diff", "--name-only", "--diff-filter=U", "-z"])?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if git(worktree, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]).is_ok() {
            git(worktree, &["merge", "--abort"])?;
        }
        if conflicts.is_empty() {
            return Err(err);
        }
        return Ok(Merge::Conflict(conflicts));
    }
    Ok(if git(worktree, &["rev-parse", "HEAD"])? == head { Merge::UpToDate } else { Merge::Merged })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Integration {
    /// Immutable task milestone actually merged, even if its branch moves later.
    pub commit: String,
    /// Explicit milestone: the task may still have later work, so do not finish its agent.
    pub milestone: bool,
    /// Uncommitted work in the branch's worktree was committed first.
    pub committed: bool,
    pub merge: Merge,
    /// Where `into` is checked out.
    pub worktree: PathBuf,
}

/// Commits what is uncommitted in `branch`'s worktree and merges `branch` into `into`,
/// in a worktree of its own at `into_path`. `into` and its worktree are created (from
/// `base_ref`) when first needed. The main checkout is never touched.
pub fn integrate(
    repo: &Path,
    task_path: &Path,
    branch: &str,
    message: &str,
    into: &str,
    into_path: &Path,
    base_ref: &str,
) -> Result<Integration> {
    integrate_with_identity(
        repo,
        task_path,
        branch,
        message,
        into,
        into_path,
        base_ref,
        &crate::identity::Identity::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn integrate_with_identity(
    repo: &Path,
    task_path: &Path,
    branch: &str,
    message: &str,
    into: &str,
    into_path: &Path,
    base_ref: &str,
    identity: &crate::identity::Identity,
) -> Result<Integration> {
    integrate_checked(
        repo,
        task_path,
        branch,
        message,
        into,
        into_path,
        base_ref,
        identity,
        &IntegrationOptions { override_busy: true, ..Default::default() },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn integrate_checked(
    repo: &Path,
    task_path: &Path,
    branch: &str,
    message: &str,
    into: &str,
    into_path: &Path,
    base_ref: &str,
    identity: &crate::identity::Identity,
    options: &IntegrationOptions,
) -> Result<Integration> {
    check_integration_claims(repo, into)?;
    let lock = worktree_lock(repo)?;
    let _turn = lock.lock().unwrap_or_else(|e| e.into_inner());
    integration_worktree(repo, into, into_path)?;
    check_integration_ready(task_path, options)?;
    let milestone = options.commit.as_deref().map(|sha| task_commit(repo, branch, Some(sha))).transpose()?;
    let has_worktree = milestone.is_none() && task_worktree_exists(repo, task_path, branch)?;
    // Check before staging, committing, creating an integration branch or merging.
    let check_identity = || {
        if let Some(commit) = &milestone {
            crate::identity::check_integration_commit(repo, branch, commit, base_ref, into, identity)
        } else if has_worktree {
            crate::identity::check_task_at(repo, task_path, branch, base_ref, Some(into), identity)
        } else {
            crate::identity::check_task_history(repo, branch, base_ref, Some(into), identity)
        }
    };
    crate::identity::require_clean(&check_identity()?)?;
    crate::identity::check_pending(identity, ".git/COMMIT_EDITMSG", message)?;
    crate::identity::check_pending(identity, ".git/MERGE_MSG", &format!("Merge branch '{branch}' into {into}"))?;
    crate::identity::check_pending(identity, ".git/AUTHOR_IDENT", &identity.label())?;
    check_branch_name(repo, branch, base_ref)?;
    check_integration_branch(repo, into, base_ref)?;
    if !branch_exists(repo, branch) {
        bail!("branch {branch} does not exist in {}", repo.display());
    }
    let committed = if has_worktree {
        crate::identity::sync_worktree_identity(task_path, identity)?;
        let committed = commit_task_worktree_checked(repo, task_path, branch, message, identity, options)?;
        recorded_worktree(repo, task_path, branch)?;
        committed
    } else {
        false
    };
    ensure_integration_branch(repo, into, base_ref)?;
    let registered = integration_worktree(repo, into, into_path)?;
    let worktree = if registered.as_ref().is_some_and(|entry| entry.path.exists()) {
        into_path.to_path_buf()
    } else {
        if registered.is_some() {
            // Prune only when this integration branch has a stale registration.
            git(repo, &["worktree", "prune"])?;
        }
        git(
            repo,
            &[
                "worktree",
                "add",
                "--no-track",
                "-B",
                into,
                "--",
                &into_path.to_string_lossy(),
                &format!("refs/heads/{into}"),
            ],
        )?;
        into_path.to_path_buf()
    };
    crate::identity::sync_worktree_identity(&worktree, identity)?;
    let commit = task_commit(repo, branch, milestone.as_deref())?;
    crate::identity::require_clean(&crate::identity::check_integration_commit(
        repo, branch, &commit, base_ref, into, identity,
    )?)?;
    let merge = merge_commit_with_identity(&worktree, &commit, identity)?;
    Ok(Integration { committed, merge, worktree, commit, milestone: milestone.is_some() })
}

/// A sandbox's writable HEAD cannot authorize host integration in its checkout. Keep the
/// owning folder in the error so the host can alert that task even after HEAD changes back.
#[derive(Debug)]
pub struct IntegrationRefClaim {
    pub worktree: PathBuf,
    pub branch: String,
}

impl std::fmt::Display for IntegrationRefClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Sandbox worktree {} claims integration ref refs/heads/{} or has unsafe admin metadata; restore its task HEAD and gitdir before integrating",
            self.worktree.display(),
            self.branch
        )
    }
}

impl std::error::Error for IntegrationRefClaim {}

/// Attribute unsafe sandbox metadata before Git's general admin checks can obscure the owner.
/// Resolve refs only through locations in the host's pins, never through commondir or gitdir.
pub fn check_integration_claims(repo: &Path, into: &str) -> Result<()> {
    let pinned = pinned_all();
    let Some(common) = locate_pins(repo, &pinned)?.and_then(|pins| pins.common_dir) else { return Ok(()) };
    let claimed_ref = format!("refs/heads/{into}");
    for pins in pinned.into_iter().filter(|pins| pins.common_dir.as_ref() == Some(&common)) {
        if pinned_claim(&pins, &claimed_ref).unwrap_or(true) {
            return Err(IntegrationRefClaim { worktree: pins.work_tree, branch: into.into() }.into());
        }
    }
    Ok(())
}

fn pinned_claim(pins: &GitPins, claimed_ref: &str) -> Result<bool> {
    let admin = pins.git_dir.as_ref().context("pinned repository has no admin folder")?;
    let common = pins.common_dir.as_ref().context("pinned repository has no common folder")?;
    let metadata = match admin.symlink_metadata() {
        // Removed worktrees can retain pins; their missing admin folders cannot claim a ref.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        metadata => metadata?,
    };
    ensure!(metadata.is_dir(), "pinned admin folder is not a directory");
    if admin != common {
        let back = admin.join(read_regular_file(&admin.join("gitdir"), 4096)?.trim());
        let expected = pins.work_tree.join(".git");
        ensure!(
            back == expected
                || back
                    .parent()
                    .and_then(|parent| parent.canonicalize().ok())
                    .zip(back.file_name())
                    .is_some_and(|(parent, name)| parent.join(name) == expected),
            "gitdir no longer names the pinned worktree"
        );
    }
    let mut value = read_regular_file(&admin.join("HEAD"), 4096)?;
    for _ in 0..8 {
        let Some(target) = value.trim().strip_prefix("ref:").map(str::trim) else { return Ok(false) };
        if target == claimed_ref {
            return Ok(true);
        }
        ensure!(target.starts_with("refs/"), "symbolic HEAD leaves pinned refs");
        let folder =
            if ["refs/bisect/", "refs/worktree/", "refs/rewritten/"].iter().any(|prefix| target.starts_with(prefix)) {
                admin
            } else {
                common
            };
        if !loose_ref_exists(folder, target)? {
            // Packed refs contain object IDs, not symrefs. An absent loose ref ends this chain.
            return Ok(false);
        }
        value = read_regular_file(&folder.join(target), 4096)?;
    }
    bail!("symbolic HEAD exceeds the integration hop limit")
}

fn integration_worktrees(repo: &Path, into: &str) -> Result<Vec<WorktreeEntry>> {
    check_integration_claims(repo, into)?;
    let checked_out: Vec<_> =
        list_worktrees(repo)?.into_iter().filter(|entry| entry.branch.as_deref() == Some(into)).collect();
    // Check every claimant before duplicate detection, so a forged claim beside the real
    // integration checkout raises the same attributable alert as a first-integration attack.
    for path in checked_out.iter().map(|entry| entry.path.as_path()) {
        // pinned() also checks ancestors and canonical paths, including aliases into a sandbox.
        if let Some(pins) = pinned(path) {
            return Err(IntegrationRefClaim { worktree: pins.work_tree, branch: into.into() }.into());
        }
    }
    ensure!(checked_out.len() <= 1, "refs/heads/{into} is claimed by multiple worktrees");
    Ok(checked_out)
}

/// Previously integrated plans may adopt one trusted, unpinned checkout outside all open
/// plans' task worktrees. Recorded destinations remain authoritative after adoption.
pub fn integration_path(
    repo: &Path,
    into: &str,
    recorded: Option<&Path>,
    configured: &Path,
    adopt_existing: bool,
    task_worktrees: &[PathBuf],
) -> Result<PathBuf> {
    let entries = integration_worktrees(repo, into)?;
    let path = recorded.unwrap_or_else(|| {
        entries
            .first()
            .filter(|entry| {
                adopt_existing
                    && entry.trusted
                    && !task_worktrees.iter().any(|task| {
                        entry.path.starts_with(task)
                            || entry
                                .path
                                .canonicalize()
                                .ok()
                                .zip(task.canonicalize().ok())
                                .is_some_and(|(path, task)| path.starts_with(task))
                    })
            })
            .map_or(configured, |entry| entry.path.as_path())
    });
    integration_worktree(repo, into, path)?;
    Ok(path.to_path_buf())
}

fn integration_worktree(repo: &Path, into: &str, into_path: &Path) -> Result<Option<WorktreeEntry>> {
    let checked_out = integration_worktrees(repo, into)?;
    ensure!(
        // A new destination may not exist yet: resolve its parents too, so an alias into
        // a sandbox cannot bypass pinned() just because its last component is missing.
        into_path.ancestors().all(|path| pinned(path).is_none()),
        "integration destination {} is inside a sandbox-pinned folder",
        into_path.display()
    );
    let Some(entry) = checked_out.into_iter().next() else { return Ok(None) };
    ensure!(
        entry.path == into_path
            || entry.path.canonicalize().ok().is_some_and(|path| into_path.canonicalize().ok().as_ref() == Some(&path)),
        "refs/heads/{into} is checked out at {}, outside its host-recorded integration path {}",
        entry.path.display(),
        into_path.display()
    );
    if entry.path.exists() {
        recorded_worktree(repo, into_path, into)?;
    }
    Ok(Some(entry))
}

/// A missing recorded task folder has no edits to commit. Never substitute another checkout,
/// including a stale registration whose writable HEAD claims the task's branch.
pub fn task_worktree_exists(repo: &Path, path: &Path, branch: &str) -> Result<bool> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ensure!(
                !list_worktrees(repo)?.iter().any(|entry| entry.branch.as_deref() == Some(branch)),
                "refs/heads/{branch} still has a worktree registration; inspect it and prune stale registrations before integrating"
            );
            Ok(false)
        }
        Err(error) => Err(error.into()),
        Ok(_) => {
            recorded_worktree(repo, path, branch)?;
            Ok(true)
        }
    }
}

/// Commit to a literal task ref with compare-and-swap. HEAD is sandbox-writable and may switch
/// after path validation; neither the parent nor the ref written here comes from HEAD.
#[cfg(test)]
fn commit_task_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
    message: &str,
    identity: &crate::identity::Identity,
) -> Result<bool> {
    commit_task_worktree_checked(
        repo,
        path,
        branch,
        message,
        identity,
        &IntegrationOptions { override_busy: true, ..Default::default() },
    )
}

#[allow(clippy::too_many_arguments)]
fn commit_task_worktree_checked(
    repo: &Path,
    path: &Path,
    branch: &str,
    message: &str,
    identity: &crate::identity::Identity,
    options: &IntegrationOptions,
) -> Result<bool> {
    let reference = format!("refs/heads/{branch}");
    let parent = commit_of(repo, &reference)?.context("task branch no longer names a commit")?;
    let tree = staging::stage(path, &["--all"])?;
    check_integration_ready(path, options)?;
    let before = git(repo, &["rev-parse", "--verify", &format!("{parent}^{{tree}}")])?;
    if tree.trim() == before.trim() {
        return Ok(false);
    }
    let args = ["commit-tree", tree.trim(), "-p", &parent, "-F", "-"];
    let mut command = command(path, &args)?;
    identity.validate().map_err(anyhow::Error::msg)?;
    crate::identity::apply_to_command(&mut command, identity);
    let commit = run(command, &args, Some(message.as_bytes()), SLOW)?;
    git(repo, &["update-ref", "--no-deref", &reference, commit.trim(), &parent])?;
    Ok(true)
}

/// Use a task's host-recorded path, even when another writable HEAD claims its branch.
pub fn recorded_worktree(repo: &Path, path: &Path, branch: &str) -> Result<WorktreeEntry> {
    let real = path.canonicalize().with_context(|| format!("recorded worktree {} is missing", path.display()))?;
    let entries: Vec<_> = list_worktrees(repo)?
        .into_iter()
        .skip(1)
        .filter(|entry| entry.path.canonicalize().ok().as_ref() == Some(&real))
        .collect();
    ensure!(
        entries.len() == 1,
        "{} is not listed as git made it (missing or duplicate recorded worktree)",
        path.display()
    );
    let entry = entries.into_iter().next().unwrap();
    ensure!(entry.trusted, "recorded worktree {} is not listed as git made it", path.display());
    ensure!(
        entry.branch.as_deref() == Some(branch),
        "recorded worktree {} is not on refs/heads/{branch}",
        path.display()
    );
    Ok(entry)
}

/// Folder-name friendly version of a branch name.
pub fn slug(branch: &str) -> String {
    branch
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Fills `{repo_parent}`, `{repo}` and `{slug}` in the configured worktree path.
pub fn worktree_path(template: &str, repo: &Path, branch: &str) -> PathBuf {
    worktree_path_with_slug(template, repo, &slug(branch))
}

pub fn worktree_path_with_slug(template: &str, repo: &Path, slug: &str) -> PathBuf {
    let slug = self::slug(slug);
    let repo_name = repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let parent = repo.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let filled = template.replace("{repo_parent}", &parent).replace("{repo}", &repo_name).replace("{slug}", &slug);
    crate::paths::expand(&filled)
}

pub fn plan_task_worktree_path(
    template: &str,
    repo: &Path,
    plan: &crate::plan::Plan,
    task: &crate::plan::Task,
    branch: &str,
) -> PathBuf {
    if task.branch.as_deref() == Some(branch)
        && let Some(path) = &task.worktree
    {
        return path.clone();
    }
    match plan.task_worktree_slug(task, branch) {
        Some(slug) => worktree_path_with_slug(template, repo, &slug),
        None => worktree_path(template, repo, branch),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn hex_branches_and_missing_hex_bases_resolve_without_shadowing_objects() {
        let (_dir, repo) = project();
        let initial = commit_of(&repo, "HEAD").unwrap().unwrap();
        for name in ["added", "cafe", "2024"] {
            git(&repo, &["branch", name]).unwrap();
            assert_eq!(qualify_ref(&repo, name).unwrap(), format!("refs/heads/{name}"));
            assert_eq!(resolve_base(&repo, name).unwrap(), format!("refs/heads/{name}"));
            assert_eq!(merge_base(&repo, name).unwrap().1, initial);
        }
        assert_eq!(resolve_base(&repo, "deadbeef").unwrap(), "refs/heads/main");
        assert_eq!(merge_base(&repo, "deadbeef").unwrap().1, initial);
        git(&repo, &["commit", "--allow-empty", "-qm", "next"]).unwrap();
        git(&repo, &["branch", &initial]).unwrap();
        assert_eq!(qualify_ref(&repo, &initial).unwrap(), format!("refs/heads/{initial}"));
        assert_eq!(commit_of(&repo, &initial).unwrap().unwrap(), initial);
    }

    #[test]
    fn a_missing_task_worktree_integrates_history_but_never_substitutes_another() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        add_worktree(&repo, &task, "task", "main").unwrap();
        std::fs::write(task.join("feature"), "feature").unwrap();
        commit_all(&task, "feature").unwrap();
        git(&repo, &["worktree", "remove", task.to_str().unwrap()]).unwrap();
        let into = repo.with_file_name("integration");
        let done = integrate(&repo, &task, "task", "finished", "integration", &into, "main").unwrap();
        assert!(!done.committed);
        assert!(into.join("feature").exists());
        let other = repo.with_file_name("other");
        git(&repo, &["worktree", "add", "-B", "task", "--", other.to_str().unwrap(), "refs/heads/task"]).unwrap();
        assert!(task_worktree_exists(&repo, &task, "task").is_err());
        std::fs::remove_dir_all(&other).unwrap();
        assert!(task_worktree_exists(&repo, &task, "task").is_err(), "stale registrations also refuse substitution");
    }

    #[test]
    fn task_commit_writes_only_its_literal_ref_after_a_head_switch() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        add_worktree(&repo, &task, "task", "main").unwrap();
        git(&repo, &["branch", "integration"]).unwrap();
        let initial = commit_of(&repo, "refs/heads/integration").unwrap().unwrap();
        recorded_worktree(&repo, &task, "task").unwrap();
        // The sandbox switches HEAD between validation and the host commit.
        git(&task, &["symbolic-ref", "HEAD", "refs/heads/integration"]).unwrap();
        std::fs::write(task.join("feature"), "feature").unwrap();
        let identity = crate::identity::Identity {
            name: Some("Test".into()),
            email: Some("test@example.org".into()),
            ..Default::default()
        };
        assert!(commit_task_worktree(&repo, &task, "task", "feature", &identity).unwrap());
        assert_eq!(commit_of(&repo, "refs/heads/integration").unwrap().unwrap(), initial);
        let tip = commit_of(&repo, "refs/heads/task").unwrap().unwrap();
        assert_ne!(tip, initial);
        assert_eq!(
            git(&repo, &["show", "-s", "--format=%P:%ae", &tip]).unwrap().trim(),
            format!("{initial}:test@example.org")
        );
        assert!(recorded_worktree(&repo, &task, "task").is_err());
    }

    #[test]
    fn integration_uses_only_the_recorded_unpinned_target() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        let existing = repo.with_file_name("old-integration-path");
        let proposed = repo.with_file_name("new-integration-path");
        add_worktree(&repo, &task, "task", "main").unwrap();
        add_worktree(&repo, &existing, "integration", "main").unwrap();
        let stale = repo.with_file_name("unrelated-stale");
        add_worktree(&repo, &stale, "unrelated", "main").unwrap();
        std::fs::remove_dir_all(&stale).unwrap();
        std::fs::write(task.join("feature"), "feature").unwrap();
        let error = integrate(&repo, &task, "task", "feature", "integration", &proposed, "main").unwrap_err();
        assert!(error.to_string().contains("host-recorded integration path"), "{error:#}");
        assert!(git(&task, &["diff", "--cached"]).unwrap().is_empty());
        let done = integrate(&repo, &task, "task", "feature", "integration", &existing, "main").unwrap();
        assert_eq!(done.worktree, existing);
        assert!(existing.join("feature").exists());
        assert!(!proposed.exists());
        assert!(
            list_worktrees(&repo).unwrap().iter().any(|entry| crate::paths::same_location(&entry.path, &stale)),
            "integration must not prune unrelated registrations: stale={}, entries={:?}",
            stale.display(),
            list_worktrees(&repo).unwrap()
        );
    }

    #[test]
    fn integration_rejects_destinations_inside_or_linked_to_a_pinned_folder() {
        use std::os::unix::fs::symlink;
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        let sandbox = repo.with_file_name("sandbox");
        add_worktree(&repo, &task, "task", "main").unwrap();
        add_worktree(&repo, &sandbox, "sandbox", "main").unwrap();
        let pins = resolve_pins(&sandbox).unwrap();
        pin(pins.clone());
        let alias = repo.with_file_name("alias");
        symlink(&sandbox, &alias).unwrap();
        for destination in [&sandbox, &sandbox.join("nested"), &alias, &alias.join("missing")] {
            let error = integrate(&repo, &task, "task", "feature", "integration", destination, "main").unwrap_err();
            assert!(error.to_string().contains("sandbox-pinned folder"), "{error:#}");
            assert!(!branch_exists(&repo, "integration"));
        }
        unpin(&pins.work_tree);
    }

    #[test]
    fn integration_attributes_a_claim_even_when_the_sandbox_forges_its_listed_path() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        let sandbox = repo.with_file_name("sandbox");
        let destination = repo.with_file_name("integration");
        add_worktree(&repo, &task, "task", "main").unwrap();
        add_worktree(&repo, &sandbox, "sandbox", "main").unwrap();
        let pins = resolve_pins(&sandbox).unwrap();
        pin(pins.clone());
        let admin = pins.git_dir.as_ref().unwrap();
        std::fs::write(admin.join("HEAD"), "ref:   refs/heads/integration\n").unwrap();
        std::fs::write(admin.join("gitdir"), destination.join(".git").to_str().unwrap()).unwrap();
        let error = integrate(&repo, &task, "task", "feature", "integration", &destination, "main").unwrap_err();
        assert_eq!(error.downcast_ref::<IntegrationRefClaim>().unwrap().worktree, pins.work_tree);
        assert!(!destination.exists());
        unpin(&pins.work_tree);
    }

    fn refuses_unsafe_integration_admin(change: impl FnOnce(&GitPins)) {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        let sandbox = repo.with_file_name("sandbox");
        let destination = repo.with_file_name("integration");
        add_worktree(&repo, &task, "task", "main").unwrap();
        add_worktree(&repo, &sandbox, "sandbox", "main").unwrap();
        std::fs::write(task.join("pending"), "must not be staged").unwrap();
        let original = commit_of(&repo, "refs/heads/task").unwrap();
        let pins = resolve_pins(&sandbox).unwrap();
        pin(pins.clone());
        change(&pins);
        let error = integrate(&repo, &task, "task", "feature", "integration", &destination, "main").unwrap_err();
        assert_eq!(error.downcast_ref::<IntegrationRefClaim>().unwrap().worktree, pins.work_tree, "{error:#}");
        assert!(!destination.exists());
        // Git's generic checks may now refuse this repository; unpin only to inspect the result.
        unpin(&pins.work_tree);
        assert_eq!(commit_of(&repo, "refs/heads/task").unwrap(), original);
        assert!(git(&task, &["diff", "--cached"]).unwrap().is_empty());
    }

    #[test]
    fn integration_attributes_non_regular_pinned_heads() {
        for kind in ["symlink", "directory", "missing", "fifo"] {
            refuses_unsafe_integration_admin(|pins| {
                let head = pins.git_dir.as_ref().unwrap().join("HEAD");
                std::fs::remove_file(&head).unwrap();
                match kind {
                    "symlink" => std::os::unix::fs::symlink("/dev/zero", &head).unwrap(),
                    "directory" => std::fs::create_dir(&head).unwrap(),
                    "fifo" => {
                        let path = std::ffi::CString::new(head.as_os_str().as_encoded_bytes()).unwrap();
                        // SAFETY: the terminated path belongs to this fixture.
                        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
                    }
                    _ => {}
                }
            });
        }
    }

    #[test]
    fn integration_attributes_chained_pinned_head_symrefs() {
        for first in ["refs/heads/alias", "refs/worktree/alias"] {
            refuses_unsafe_integration_admin(|pins| {
                let admin = pins.git_dir.as_ref().unwrap();
                let common = pins.common_dir.as_ref().unwrap();
                let first_file = if first.starts_with("refs/worktree/") { admin } else { common }.join(first);
                std::fs::create_dir_all(first_file.parent().unwrap()).unwrap();
                std::fs::write(admin.join("HEAD"), format!("ref: {first}\n")).unwrap();
                std::fs::write(first_file, "ref: refs/heads/second\n").unwrap();
                std::fs::write(common.join("refs/heads/second"), "ref: refs/heads/integration\n").unwrap();
                std::fs::write(admin.join("commondir"), "/untrusted-common\n").unwrap();
                assert!(pinned_claim(pins, "refs/heads/integration").unwrap());
            });
        }
    }

    #[test]
    fn integration_head_resolution_rejects_cycles_and_escapes() {
        for target in ["refs/heads/cycle", "refs/heads/../../outside", "/outside", "refs/heads/linked/alias"] {
            refuses_unsafe_integration_admin(|pins| {
                let admin = pins.git_dir.as_ref().unwrap();
                let common = pins.common_dir.as_ref().unwrap();
                std::fs::write(admin.join("HEAD"), format!("ref: {target}\n")).unwrap();
                std::fs::write(common.join("refs/heads/cycle"), "ref: refs/heads/cycle\n").unwrap();
                std::os::unix::fs::symlink("/", common.join("refs/heads/linked")).unwrap();
            });
        }
    }

    #[test]
    fn integration_attributes_a_redirected_gitdir_even_with_an_ordinary_head() {
        refuses_unsafe_integration_admin(|pins| {
            let admin = pins.git_dir.as_ref().unwrap();
            std::fs::write(admin.join("gitdir"), "/elsewhere/.git\n").unwrap();
        });
    }

    #[test]
    fn legacy_integration_paths_require_one_trusted_unpinned_checkout() {
        let (_dir, repo) = project();
        let old = repo.with_file_name("old-integration");
        let configured = repo.with_file_name("new-integration");
        assert_eq!(integration_path(&repo, "integration", None, &configured, true, &[]).unwrap(), configured);
        add_worktree(&repo, &old, "integration", "main").unwrap();
        assert_eq!(
            integration_path(&repo, "integration", None, &configured, true, &[]).unwrap(),
            old.canonicalize().unwrap()
        );
        assert!(integration_path(&repo, "integration", None, &configured, false, &[]).is_err());
        assert!(integration_path(&repo, "integration", Some(&configured), &configured, true, &[]).is_err());
        let pins = resolve_pins(&old).unwrap();
        pin(pins.clone());
        let error = integration_path(&repo, "integration", None, &configured, true, &[]).unwrap_err();
        assert!(error.downcast_ref::<IntegrationRefClaim>().is_some());
        unpin(&pins.work_tree);
        let other = repo.with_file_name("other");
        add_worktree(&repo, &other, "other", "main").unwrap();
        git(&other, &["symbolic-ref", "HEAD", "refs/heads/integration"]).unwrap();
        assert!(
            integration_path(&repo, "integration", None, &configured, true, &[])
                .unwrap_err()
                .to_string()
                .contains("multiple")
        );
        git(&other, &["symbolic-ref", "HEAD", "refs/heads/other"]).unwrap();
        std::fs::write(old.join(".git"), "invalid pointer\n").unwrap();
        assert!(integration_path(&repo, "integration", None, &configured, true, &[]).is_err());
    }

    #[test]
    fn integration_adoption_excludes_task_worktrees_and_their_aliases() {
        let (_dir, repo) = project();
        let parent = repo.with_file_name("task-parent");
        std::fs::create_dir(&parent).unwrap();
        let candidate = parent.join("integration");
        let configured = repo.with_file_name("host-integration");
        add_worktree(&repo, &candidate, "integration", "main").unwrap();
        let alias = repo.with_file_name("task-alias");
        std::os::unix::fs::symlink(&parent, &alias).unwrap();
        for task in [&candidate, &parent, &alias, &alias.join("integration")] {
            let error = integration_path(&repo, "integration", None, &configured, true, std::slice::from_ref(task))
                .unwrap_err();
            assert!(error.to_string().contains("host-recorded integration path"), "{error:#}");
        }
        // A task elsewhere must not prevent a legacy plan from adopting this checkout.
        assert_eq!(
            integration_path(&repo, "integration", None, &configured, true, std::slice::from_ref(&repo)).unwrap(),
            candidate.canonicalize().unwrap()
        );
        assert!(!configured.exists());
    }

    #[test]
    fn an_empty_refusal_map_does_no_path_io() {
        assert_eq!(
            lookup_git_refusal(&HashMap::new(), Path::new("/any"), || panic!("canonicalized an empty refusal map")),
            None
        );
    }

    #[test]
    fn history_identity_checks_do_not_discover_a_worktree_from_head() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        add_worktree(&repo, &task, "task", "main").unwrap();
        std::fs::write(task.join("untracked"), "privateword").unwrap();
        let identity =
            crate::identity::Identity { forbidden_words: Some(vec!["privateword".into()]), ..Default::default() };
        assert!(!crate::identity::check_task_at(&repo, &task, "task", "main", None, &identity).unwrap().is_empty());
        assert!(crate::identity::check_task_history(&repo, "task", "main", None, &identity).unwrap().is_empty());
    }

    #[test]
    fn host_bases_ignore_refs_that_shadow_remote_and_local_names() {
        let (_dir, repo) = project();
        let baseline = commit_of(&repo, "refs/heads/main").unwrap().unwrap();
        git(&repo, &["update-ref", "refs/remotes/origin/main", &baseline]).unwrap();
        let task = repo.with_file_name("task");
        add_worktree(&repo, &task, "task", "origin/main").unwrap();
        std::fs::write(task.join("b.txt"), "task change\n").unwrap();
        commit_all(&task, "task change").unwrap();
        let injected = commit_of(&task, "HEAD").unwrap().unwrap();
        for reference in ["refs/tags/origin/main", "refs/origin/main", "refs/tags/main", "refs/main"] {
            git(&repo, &["update-ref", reference, &injected]).unwrap();
        }
        assert_eq!(resolve_base(&repo, "origin/main").unwrap(), "refs/remotes/origin/main");
        assert_eq!(resolve_base(&repo, "main").unwrap(), "refs/heads/main");
        for base in ["origin/main", "refs/remotes/origin/main", "main"] {
            let diff = diff_against_base(&task, base, None).unwrap();
            assert_eq!(diff.base, baseline);
            assert!(diff.files.iter().any(|file| file.path() == "b.txt"), "{base}");
        }
        assert_eq!(worktree_of(&repo).unwrap().branch.as_deref(), Some("main"));
        let next = repo.with_file_name("next");
        add_worktree(&repo, &next, "next", "origin/main").unwrap();
        assert_eq!(commit_of(&next, "HEAD").unwrap().unwrap(), baseline);
    }

    #[test]
    fn host_object_reads_ignore_replacement_refs_with_and_without_pins() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        add_worktree(&repo, &task, "task", "main").unwrap();
        let initial = commit_of(&repo, "HEAD").unwrap().unwrap();
        let original = git(&repo, &["cat-file", "commit", &initial]).unwrap();
        let replacement = git(&repo, &["commit-tree", "HEAD^{tree}", "-m", "injected replacement"]).unwrap();
        git(&repo, &["update-ref", &format!("refs/replace/{initial}"), replacement.trim()]).unwrap();
        let raw = Command::new("git").arg("-C").arg(&repo).args(["cat-file", "commit", &initial]).output().unwrap();
        assert!(String::from_utf8_lossy(&raw.stdout).contains("injected replacement"));
        assert_eq!(git(&task, &["cat-file", "commit", &initial]).unwrap(), original);
        let pins = resolve_pins(&task).unwrap();
        pin(pins.clone());
        assert_eq!(git(&repo, &["cat-file", "commit", &initial]).unwrap(), original);
        assert_eq!(git(&task, &["cat-file", "commit", &initial]).unwrap(), original);
        unpin(&pins.work_tree);
    }

    #[test]
    fn nested_admin_special_files_block_host_writes() {
        use std::os::unix::fs::symlink;
        for kind in ["fifo", "link", "directory link", "socket"] {
            let dir = crate::test_support::tempdir_in("/tmp").unwrap();
            let repo = dir.path().join("app");
            std::fs::create_dir(&repo).unwrap();
            init(&repo);
            let task = repo.with_file_name("task");
            add_worktree(&repo, &task, "task", "main").unwrap();
            let pins = resolve_pins(&task).unwrap();
            let folder = pins.git_dir.as_ref().unwrap().join("logs/refs/heads/deep");
            std::fs::create_dir_all(&folder).unwrap();
            let file = folder.join("entry");
            let _socket = match kind {
                "fifo" => {
                    assert!(Command::new("mkfifo").arg(&file).status().unwrap().success());
                    None
                }
                "link" => {
                    symlink("/dev/zero", &file).unwrap();
                    None
                }
                "directory link" => {
                    symlink(dir.path(), &file).unwrap();
                    None
                }
                _ => Some(std::os::unix::net::UnixListener::bind(&file).unwrap()),
            };
            pin(pins.clone());
            std::fs::write(repo.join("pending.txt"), "pending\n").unwrap();
            let result = git(&repo, &["add", "--all"]);
            assert!(format!("{:#}", result.unwrap_err()).contains(&file.display().to_string()), "{kind}");
            assert!(git(&task, &["commit", "--allow-empty", "-m", "must not commit"]).is_err());
            unpin(&pins.work_tree);
        }
    }

    #[test]
    fn integration_commits_the_recorded_worktree_despite_another_heads_branch_claim() {
        let (_dir, repo) = project();
        let decoy = repo.with_file_name("a-decoy");
        let task = repo.with_file_name("z-task");
        add_worktree(&repo, &decoy, "decoy", "main").unwrap();
        add_worktree(&repo, &task, "task", "main").unwrap();
        let decoy_pins = resolve_pins(&decoy).unwrap();
        std::fs::write(decoy_pins.git_dir.as_ref().unwrap().join("HEAD"), "ref: refs/heads/task\n").unwrap();
        std::fs::write(decoy.join("decoy.txt"), "must stay uncommitted\n").unwrap();
        std::fs::write(task.join("task.txt"), "recorded task\n").unwrap();
        let into = repo.with_file_name("integration");
        let done = integrate(&repo, &task, "task", "recorded task", "integration", &into, "main").unwrap();
        assert!(done.committed);
        assert!(into.join("task.txt").exists());
        assert!(!into.join("decoy.txt").exists());
        assert!(git(&decoy, &["status", "--porcelain"]).unwrap().contains("decoy.txt"));
        git(&repo, &["update-ref", "refs/tags/task", &commit_of(&repo, "refs/heads/main").unwrap().unwrap()]).unwrap();
        assert_eq!(merge(&into, "task").unwrap(), Merge::UpToDate);
        assert!(integrate(&repo, &task, "decoy", "wrong task", "integration", &into, "main").is_err());
    }

    #[test]
    fn task_branch_validation_agrees_with_git() {
        let (_dir, repo) = project();
        for branch in [
            "atomics/sample-1/run_2",
            "task",
            "task//a",
            "task/",
            "task/a.lock",
            "task/a..b",
            "task/.bad",
            "task/with.dot",
            "task/a b",
        ] {
            let name = format!("refs/heads/{branch}");
            assert_eq!(valid_ref_name(&repo, &name), git(&repo, &["check-ref-format", &name]).is_ok(), "{branch}");
        }
    }

    #[test]
    fn branch_validation_does_not_expand_checkout_history() {
        let (_dir, repo) = project();
        git(&repo, &["switch", "-c", "feature"]).unwrap();
        assert!(check_branch_name(&repo, "@{-1}", "origin/main").is_err());
        assert!(check_branch_name(&repo, "HEAD", "origin/main").is_err());
    }

    #[test]
    fn branch_allocation_reads_names_without_opening_objects_or_logs() {
        let (_dir, repo) = project();
        let object = git(&repo, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        let file = repo.join(".git/objects").join(&object[..2]).join(&object[2..]);
        std::fs::remove_file(&file).unwrap();
        assert!(Command::new("mkfifo").arg(file).status().unwrap().success());
        let log = repo.join(".git/logs/HEAD");
        std::fs::remove_file(&log).unwrap();
        assert!(Command::new("mkfifo").arg(log).status().unwrap().success());
        assert!(branch_ref_exists(&repo, "main").unwrap());
        assert!(!branch_ref_exists(&repo, "missing").unwrap());
        // Packed occupancy also needs no object; loose shadowing is checked first.
        std::fs::write(repo.join(".git/packed-refs"), format!("{object} refs/heads/packed\n")).unwrap();
        assert!(branch_ref_exists(&repo, "packed").unwrap());
    }

    #[test]
    fn ref_probes_refuse_non_regular_loose_branch_files_before_starting_git() {
        let (_dir, repo) = project();
        for name in ["fifo", "link"] {
            let path = repo.join(".git/refs/heads").join(name);
            if name == "fifo" {
                assert!(Command::new("mkfifo").arg(&path).status().unwrap().success());
            } else {
                std::os::unix::fs::symlink("/dev/zero", &path).unwrap();
            }
            let full = format!("refs/heads/{name}");
            for args in [
                vec!["show-ref", "--verify", &full],
                vec!["rev-parse", "--verify", &full],
                vec!["merge-base", "--is-ancestor", &full, "HEAD"],
            ] {
                let result = command(&repo, &args);
                assert!(result.is_err(), "git would read {full}: {args:?}");
            }
        }
    }

    #[test]
    fn worktree_registration_survives_the_private_git_config_directory() {
        let (_dir, repo) = project();
        let linked = repo.join("../task checkout");
        git(&repo, &["worktree", "add", "--no-checkout", "--", "../task checkout", "HEAD"]).unwrap();
        let pins = resolve_pins(&linked).unwrap();
        assert_eq!(pins.common_dir, Some(repo.canonicalize().unwrap().join(".git")));
        assert_eq!(git(&linked, &["rev-parse", "HEAD"]).unwrap(), git(&repo, &["rev-parse", "HEAD"]).unwrap());
        assert!(!linked.join("a.txt").exists());
    }

    #[test]
    fn a_failed_worktree_add_leaves_no_branch_or_worktree_and_a_retry_starts_over() {
        let (dir, repo) = project();
        let at = |name: &str| dir.path().join(name);
        let worktrees = |repo: &Path| list_worktrees(repo).unwrap().len();
        // A filter checkout needs and cannot run, as an LFS repository's on a bare PATH. Not named `lfs`:
        // `git lfs install --system`, as on CI's machines, gives that filter a `process` command, which
        // git prefers over these.
        run(&repo, &["config", "filter.test-lfs.clean", "cat"]);
        run(&repo, &["config", "filter.test-lfs.smudge", "atomics-test-missing-lfs smudge"]);
        run(&repo, &["config", "filter.test-lfs.required", "true"]);
        std::fs::write(repo.join(".gitattributes"), "*.bin filter=test-lfs -text\n").unwrap();
        std::fs::write(repo.join("asset.bin"), "asset\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "asset"]);
        // A non-directory parent prevents both creation and registration. Failure must
        // roll back only a new branch, keeping one that already existed at the base.
        std::fs::write(at("occupied"), "keep").unwrap();
        let unavailable = at("occupied").join("child");
        assert!(add_worktree(&repo, &unavailable, "task", "main").is_err());
        assert!(!branch_exists(&repo, "task"));
        run(&repo, &["branch", "left", "main"]);
        assert!(add_worktree(&repo, &unavailable, "left", "main").is_err());
        assert!(branch_exists(&repo, "left"));
        assert_eq!(worktrees(&repo), 1);
        add_worktree(&repo, &at("left-2"), "left", "main").unwrap();
        assert_eq!(worktree_of(&at("left-2")).unwrap().branch.as_deref(), Some("left"));
        assert_eq!(std::fs::read_to_string(at("left-2").join("asset.bin")).unwrap(), "asset\n");
        add_worktree(&repo, &at("task"), "task", "main").unwrap();
        assert_eq!(worktrees(&repo), 3);
        // A worktree already where the next one would go is left as it is, work and all.
        std::fs::write(at("task").join("work.txt"), "uncommitted\n").unwrap();
        add_worktree(&repo, &at("task"), "other", "main").unwrap_err();
        assert!(!branch_exists(&repo, "other"));
        assert_eq!(worktrees(&repo), 3);
        assert_eq!(std::fs::read_to_string(at("task").join("work.txt")).unwrap(), "uncommitted\n");

        // One elsewhere is refused, and kept.
        run(&repo, &["branch", "moved", "main~1"]);
        let error = add_worktree(&repo, &at("moved"), "moved", "main").unwrap_err();
        assert!(format!("{error:#}").contains("branch moved already exists at"), "{error:#}");
        assert!(branch_exists(&repo, "moved"));
        assert!(!at("moved").exists());
    }

    #[test]
    fn a_stopped_worktree_add_is_unregistered_although_git_left_it_locked() {
        let (dir, repo) = project();
        let path = dir.path().join("stopped");
        git(&repo, &["worktree", "add", "-q", "--no-track", "-b", "stopped", &path.to_string_lossy(), "main"]).unwrap();
        git(&repo, &["worktree", "lock", "--reason", "initializing", &path.to_string_lossy()]).unwrap();
        remove_half_made_worktree(&repo, &path).unwrap();
        assert_eq!(list_worktrees(&repo).unwrap().len(), 1);
        assert!(!path.exists());
        // Nothing registered there: nothing to do.
        remove_half_made_worktree(&repo, &path).unwrap();
    }

    fn run(dir: &Path, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(dir).args(args).status().unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn init(p: &Path) {
        run(p, &["init", "-q", "-b", "main"]);
        run(p, &["config", "user.email", "ATOMICS@test"]);
        run(p, &["config", "user.name", "atomics"]);
        std::fs::write(p.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        run(p, &["add", "."]);
        run(p, &["commit", "-q", "-m", "base"]);
    }

    fn repo() -> crate::test_support::TempDir {
        let dir = crate::test_support::tempdir().unwrap();
        init(dir.path());
        dir
    }

    /// A repository at `<tmp>/app`, so worktrees next to it are cleaned up with it.
    pub(crate) fn project() -> (crate::test_support::TempDir, PathBuf) {
        let dir = crate::test_support::tempdir().unwrap();
        let repo = dir.path().join("app");
        std::fs::create_dir(&repo).unwrap();
        init(&repo);
        (dir, repo)
    }

    /// What a sandbox can plant in a git folder it writes: a git folder of its own that sees the
    /// repository's objects and refs, with a config whose fsmonitor and hooks leave `marker`.
    fn plant_hostile_git_dir(evil: &Path, real: &Path, head: &str, marker: &Path) {
        fn copy_folder(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy_folder(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        std::fs::create_dir_all(evil.join("hooks")).unwrap();
        // Keep this a live planted repository with regular files: nested special files are now
        // rejected first, while these tests exercise redirect and submodule protections too.
        copy_folder(&real.join("objects"), &evil.join("objects"));
        copy_folder(&real.join("refs"), &evil.join("refs"));
        std::fs::write(evil.join("HEAD"), format!("ref: {head}\n")).unwrap();
        let hook = evil.join("hooks/reference-transaction");
        crate::test_support::write_program(&hook, format!("#!/bin/sh\n: > '{}'\n", marker.display()));
        let config = format!(
            "[core]\n\trepositoryformatversion = 0\n\tfsmonitor = {}\n\thooksPath = {}\n",
            hook.display(),
            evil.join("hooks").display()
        );
        std::fs::write(evil.join("config"), config).unwrap();
    }

    #[derive(Debug, Clone, Copy)]
    enum Redirect {
        /// A linked worktree's `.git` file names a git folder of the sandbox's own.
        GitFile,
        /// A linked worktree's `<common>/worktrees/<id>/commondir` names another common dir.
        WorktreeCommondir,
        /// A main checkout's `.git/commondir` does.
        MainCommondir,
    }

    #[test]
    fn pinned_git_never_follows_a_sandboxs_redirects_to_its_own_config() {
        for redirect in [Redirect::GitFile, Redirect::WorktreeCommondir, Redirect::MainCommondir] {
            let (dir, repo) = project();
            let marker = dir.path().join("hook-ran");
            let folder = match redirect {
                Redirect::MainCommondir => repo.clone(),
                _ => {
                    let worktree = repo.with_file_name("app-task");
                    add_worktree(&repo, &worktree, "task", "main").unwrap();
                    worktree
                }
            };
            // Recorded when the session starts, before the sandbox has written anything.
            let pins = resolve_pins(&folder).unwrap();
            let (git_dir, common) = (pins.git_dir.clone().unwrap(), pins.common_dir.clone().unwrap());
            assert_eq!(pins.work_tree, folder.canonicalize().unwrap());
            assert_eq!(common, repo.join(".git").canonicalize().unwrap());

            let evil = git_dir.join("evil");
            let head = if matches!(redirect, Redirect::MainCommondir) { "refs/heads/main" } else { "refs/heads/task" };
            plant_hostile_git_dir(&evil, &common, head, &marker);
            match redirect {
                Redirect::GitFile => std::fs::write(folder.join(".git"), format!("gitdir: {}\n", evil.display())),
                Redirect::WorktreeCommondir | Redirect::MainCommondir => {
                    std::fs::write(git_dir.join("commondir"), format!("{}\n", evil.display()))
                }
            }
            .unwrap();
            std::fs::write(folder.join("a.txt"), "one\nTWO\nthree\n").unwrap();

            assert!(resolve_pins(&folder).is_err(), "{redirect:?}");
            assert!(diff_against_base(&folder, "main", None).is_err());
            assert!(!marker.exists());

            pin(pins.clone());
            if !matches!(redirect, Redirect::GitFile) {
                let error = diff_against_base(&folder, "main", None).unwrap_err();
                assert!(format!("{error:#}").contains("commondir"), "{error:#}");
                assert!(git_input(&folder, &["update-ref", "--stdin"], b"start\n").is_err());
                assert!(!marker.exists());
                unpin(&pins.work_tree);
                continue;
            }
            let tip = commit_of(&repo, "refs/heads/main").unwrap().unwrap();
            git_input(
                &folder,
                &["update-ref", "--stdin"],
                format!("start\noption no-deref\nupdate refs/heads/host-probe {tip}\nprepare\ncommit\n").as_bytes(),
            )
            .unwrap();
            assert_eq!(
                std::fs::read_to_string(common.join("refs/heads/host-probe")).unwrap(),
                format!("{tip}\n"),
                "{redirect:?}"
            );
            let diff = diff_against_base(&folder, "main", None).unwrap();
            assert_eq!(diff.files.iter().map(FileDiff::path).collect::<Vec<_>>(), ["a.txt"], "{redirect:?}");
            assert_eq!(worktree_of(&folder).unwrap().branch.as_deref(), Some(&head["refs/heads/".len()..]));
            let health = worktree_health(&repo, "main").unwrap();
            assert_eq!(common_dir(&folder).unwrap(), common);
            commit_all(&folder, "task work").unwrap();
            match redirect {
                // Clean linked checkouts restore their recorded git pointers before removal.
                Redirect::GitFile | Redirect::WorktreeCommondir => {
                    assert_eq!(health[0].dirty_files, 1, "{health:?}");
                    remove_worktree(&repo, &folder, None, false).unwrap();
                    assert!(!folder.exists());
                }
                Redirect::MainCommondir => {}
            }
            assert!(!marker.exists(), "{redirect:?}: host git ran the sandbox's hook");
            unpin(&pins.work_tree);
        }
    }

    #[test]
    fn pinned_git_never_runs_in_a_submodule_the_sandbox_adds() {
        let (dir, repo) = project();
        let worktree = repo.with_file_name("app-task");
        add_worktree(&repo, &worktree, "task", "main").unwrap();
        let pins = resolve_pins(&worktree).unwrap();
        let marker = dir.path().join("hook-ran");
        // A gitlink in the worktree's index, its folder's .git naming a planted git folder,
        // and a .gitmodules asking git to look inside it.
        let evil = pins.git_dir.clone().unwrap().join("evil");
        plant_hostile_git_dir(&evil, pins.common_dir.as_ref().unwrap(), "refs/heads/main", &marker);
        std::fs::create_dir(worktree.join("sub")).unwrap();
        std::fs::write(worktree.join("sub/.git"), format!("gitdir: {}\n", evil.display())).unwrap();
        let head = git(&repo, &["rev-parse", "main"]).unwrap();
        git(&worktree, &["update-index", "--add", "--cacheinfo", &format!("160000,{},sub", head.trim())]).unwrap();
        std::fs::write(
            worktree.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = none\n",
        )
        .unwrap();
        git(&worktree, &["status", "--porcelain"]).unwrap();
        assert!(!marker.exists());
        let index = git(&worktree, &["write-tree"]).unwrap();
        assert!(git(&worktree, &["add", "--all"]).is_err());
        assert_eq!(git(&worktree, &["write-tree"]).unwrap(), index);

        pin(pins.clone());
        let task_tip = commit_of(&repo, "refs/heads/task").unwrap();
        assert!(commit_all(&worktree, "pending").is_err());
        assert!(
            integrate(&repo, &worktree, "task", "pending", "integration", &dir.path().join("integration"), "main")
                .is_err()
        );
        assert_eq!(git(&worktree, &["write-tree"]).unwrap(), index);
        assert_eq!(commit_of(&repo, "refs/heads/task").unwrap(), task_tip);
        let diff = diff_against_base(&worktree, "main", None).unwrap();
        assert!(diff.files.iter().any(|file| file.path() == "sub"), "the submodule itself still shows");
        worktree_health(&repo, "main").unwrap();
        assert!(remove_worktree(&repo, &worktree, None, false).is_err(), "untracked .gitmodules");
        assert!(!marker.exists(), "host git ran git in the sandbox's submodule");
        unpin(&pins.work_tree);
    }

    #[test]
    fn pins_refuse_worktree_config_and_stop_git_outside_a_repository() {
        let (dir, repo) = project();
        let worktree = repo.with_file_name("app-task");
        add_worktree(&repo, &worktree, "task", "main").unwrap();
        run(&repo, &["config", "extensions.worktreeConfig", "true"]);
        let error = resolve_pins(&worktree).unwrap_err();
        assert!(format!("{error:#}").contains("extensions.worktreeConfig"), "{error:#}");
        run(&repo, &["config", "extensions.worktreeConfig", "false"]);
        assert!(resolve_pins(&worktree).is_ok());

        // A folder outside any repository stays that way for host git, whatever .git appears in it.
        let plain = dir.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        let pins = resolve_pins(&plain).unwrap();
        assert_eq!((pins.git_dir.as_ref(), pins.common_dir.as_ref()), (None, None));
        pin(pins.clone());
        run(&plain, &["init", "-q"]);
        assert!(git(&plain.join(".git"), &["status"]).is_err());
        assert!(diff_against_base(&plain, "main", None).is_err());
        unpin(&pins.work_tree);
        assert!(git(&plain, &["status"]).is_ok());
    }

    /// `f`'s result, failing the test when it takes longer than host git ever should here.
    fn promptly<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()));
        rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap_or_else(|_| panic!("{what} hung"))
    }

    #[test]
    fn worktrees_a_sandbox_lists_from_its_git_folder_are_never_entered() {
        for target in ["planted", "elsewhere", "main", "peer"] {
            let (dir, repo) = project();
            let marker = dir.path().join("hook-ran");
            let worktree = repo.with_file_name("app-task");
            let peer = repo.with_file_name("app-peer");
            add_worktree(&repo, &worktree, "task", "main").unwrap();
            add_worktree(&repo, &peer, "peer", "main").unwrap();
            let pins = resolve_pins(&worktree).unwrap();
            let (git_dir, common) = (pins.git_dir.clone().unwrap(), pins.common_dir.clone().unwrap());
            pin(pins.clone());

            // The sandbox writes its read-write <common>/worktrees/<id>/gitdir to name a folder of its
            // choosing: a repository it plants in that same git folder, whose config runs a hook, an
            // unrelated repository, or another checkout.
            let listed = match target {
                "planted" => {
                    let evil = git_dir.join("evil");
                    plant_hostile_git_dir(&evil.join(".git"), &common, "refs/heads/task", &marker);
                    std::fs::create_dir_all(evil.join("target")).unwrap();
                    evil
                }
                "elsewhere" => {
                    let other = dir.path().join("other");
                    std::fs::create_dir(&other).unwrap();
                    init(&other);
                    other
                }
                "main" => repo.clone(),
                _ => peer.clone(),
            };
            std::fs::write(git_dir.join("gitdir"), format!("{}\n", listed.join(".git").display())).unwrap();
            let entries = list_worktrees(&repo).unwrap();
            let real = listed.canonicalize().unwrap();
            let fake: Vec<_> = entries.iter().skip(1).filter(|e| e.path.canonicalize().unwrap() == real).collect();
            // A checkout named twice is listed twice, and trusted neither time.
            assert_eq!(fake.len(), if target == "peer" { 2 } else { 1 }, "{target}: {entries:?}");
            assert!(fake.iter().all(|entry| !entry.trusted), "{target}: {entries:?}");
            assert!(entries[0].trusted, "{target}: the main checkout is git's own: {entries:?}");
            let peer_trusted = entries.iter().any(|e| e.trusted && e.branch.as_deref() == Some("peer"));
            assert_eq!(peer_trusted, target != "peer", "{target}: {entries:?}");
            if target == "planted" {
                let error = git(&listed, &["status"]).unwrap_err();
                assert!(format!("{error:#}").contains("a git folder a sandbox writes"), "{error:#}");
            }
            let health = worktree_health(&repo, "main").unwrap();
            let row = health.iter().find(|h| h.branch.as_deref() == Some("task")).unwrap();
            assert!(row.untrusted && !row.is_safe_to_remove(), "{target}: {health:?}");
            assert!(remove_worktree(&repo, &listed, None, false).is_err(), "{target}");
            assert!(listed.exists() && worktree.exists());
            let error =
                integrate(&repo, &worktree, "task", "task (t1)", "plan", &repo.with_file_name("app-plan"), "main");
            let error = error.unwrap_err();
            assert_eq!(
                error.downcast_ref::<IntegrationRefClaim>().unwrap().worktree,
                pins.work_tree,
                "{target}: {error:#}"
            );
            assert_eq!(main_checkout(&worktree).unwrap(), repo.canonicalize().unwrap());
            diff_against_base(&repo, "main", None).unwrap();
            assert!(!marker.exists(), "{target}: host git ran the sandbox's hook");
            unpin(&pins.work_tree);
        }
    }

    #[test]
    fn special_files_in_a_sandboxed_worktrees_git_folder_never_keep_host_git_waiting() {
        for (name, kind) in [
            ("HEAD", "fifo"),
            ("commondir", "fifo"),
            ("gitdir", "fifo"),
            ("index", "fifo"),
            ("locked", "fifo"),
            ("HEAD", "zero"),
        ] {
            let (_dir, repo) = project();
            let worktree = repo.with_file_name("app-task");
            add_worktree(&repo, &worktree, "task", "main").unwrap();
            let pins = resolve_pins(&worktree).unwrap();
            pin(pins.clone());
            let file = pins.git_dir.clone().unwrap().join(name);
            let _ = std::fs::remove_file(&file);
            match kind {
                "fifo" => assert!(Command::new("mkfifo").arg(&file).status().unwrap().success()),
                _ => std::os::unix::fs::symlink("/dev/zero", &file).unwrap(),
            }
            let what = format!("{name} as a {kind}");
            let (r, w) = (repo.clone(), worktree.clone());
            let results = promptly(&what, move || {
                [
                    list_worktrees(&r).map(drop),
                    worktree_health(&r, "main").map(drop),
                    diff_against_base(&w, "main", None).map(drop),
                    main_checkout(&w).map(drop),
                    git(&r, &["branch", "-d", "task"]).map(drop),
                    git(&r, &["status"]).map(drop),
                    resolve_pins(&w).map(drop),
                ]
            });
            for result in results {
                let error = format!("{:#}", result.unwrap_err());
                assert!(error.contains(name), "{what}: {error}");
            }
            // Its git files no longer look as git made them, so the folder stays pinned once its sandbox goes.
            unpin(&pins.work_tree);
            assert!(promptly(&what, move || resolve_pins(&worktree)).is_err(), "{what}");
        }
    }

    #[test]
    fn host_git_starts_without_a_controlling_terminal() {
        const PROBE: &str = "ATOMICS_GIT_SESSION_PROBE";
        if std::env::var_os(PROBE).is_some() {
            // A new session has no controlling terminal, so ssh's /dev/tty prompt fails
            // instead of stopping the process group until the host git timeout.
            assert_eq!(unsafe { libc::getsid(0) }, std::process::id() as i32);
            return;
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "git::tests::host_git_starts_without_a_controlling_terminal", "--nocapture"]);
        command.env(PROBE, "1");
        let result = output(command, &["session probe"], None, Duration::from_secs(10)).unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
    }

    #[test]
    fn host_git_that_waits_is_stopped_at_its_timeout() {
        let (dir, repo) = project();
        let fifo = dir.path().join("fifo");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let started = std::time::Instant::now();
        let fifo_text = fifo.display().to_string();
        let args = ["config", "--file", &fifo_text, "--list"];
        let mut reader = host::base();
        reader.args(args);
        let error = super::run(reader, &args, None, Duration::from_millis(500)).unwrap_err();
        assert!(format!("{error:#}").contains("did not finish within"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(timeout(&["status"]), QUICK);
        assert_eq!(timeout(&["-c", "a=b", "worktree", "add", "x"]), SLOW);
        assert_eq!(timeout(&["merge", "--no-ff", "x"]), SLOW);
        assert_eq!(git_input(&repo, &["hash-object", "--stdin"], b"x\n").unwrap().trim().len(), 40);
    }

    #[test]
    fn is_ancestor_maps_gits_answer_and_stops_where_git_does_not_run() {
        let (dir, repo) = project();
        run(&repo, &["branch", "task"]);
        run(&repo, &["commit", "-q", "--allow-empty", "-m", "later"]);
        assert_eq!(is_ancestor(&repo, "refs/heads/task", "refs/heads/main").unwrap(), Some(true));
        assert_eq!(is_ancestor(&repo, "refs/heads/main", "refs/heads/task").unwrap(), Some(false));
        assert_eq!(is_ancestor(&repo, "refs/heads/missing", "refs/heads/main").unwrap(), None);
        assert_eq!(timeout(&["merge-base", "--is-ancestor", "a", "b"]), QUICK);

        // It runs through the guarded runner, which refuses a repository a sandbox planted.
        let worktree = repo.with_file_name("app-task");
        add_worktree(&repo, &worktree, "sandboxed", "main").unwrap();
        let pins = resolve_pins(&worktree).unwrap();
        pin(pins.clone());
        let evil = pins.git_dir.clone().unwrap().join("evil");
        plant_hostile_git_dir(
            &evil.join(".git"),
            pins.common_dir.as_ref().unwrap(),
            "refs/heads/main",
            &dir.path().join("hook-ran"),
        );
        let error = is_ancestor(&evil, "refs/heads/task", "refs/heads/main").unwrap_err();
        assert!(format!("{error:#}").contains("a git folder a sandbox writes"), "{error:#}");
        assert_eq!(is_ancestor(&worktree, "refs/heads/task", "refs/heads/main").unwrap(), Some(true));
        unpin(&pins.work_tree);
    }

    #[test]
    fn commit_of_answers_none_for_a_missing_ref_within_the_time_limit() {
        let (_dir, repo) = project();
        let main = git(&repo, &["rev-parse", "refs/heads/main"]).unwrap();
        assert_eq!(commit_of(&repo, "refs/heads/main").unwrap().as_deref(), Some(main.trim()));
        assert_eq!(commit_of(&repo, "refs/heads/missing").unwrap(), None);
        assert_eq!(timeout(&["rev-parse", "--verify", "--quiet", "HEAD"]), QUICK);
    }

    #[test]
    fn host_git_never_prompts_on_the_terminal() {
        let (_dir, repo) = project();
        let alias = "alias.prompt-setting=!printenv GIT_TERMINAL_PROMPT";
        assert_eq!(git(&repo, &["-c", alias, "prompt-setting"]).unwrap().trim(), "0");
        // A credential git would have to ask for fails rather than stopping git on the terminal.
        let input = b"protocol=https\nhost=atomics.invalid\n\n";
        let args = ["-c", "credential.helper=", "-c", "core.askPass=", "credential", "fill"];
        if std::env::var_os("GIT_ASKPASS").is_none() && std::env::var_os("SSH_ASKPASS").is_none() {
            let error = git_input(&repo, &args, input).unwrap_err();
            assert!(format!("{error:#}").contains("terminal prompts disabled"), "{error:#}");
        }
    }

    #[test]
    fn hooks_and_fsmonitor_never_run_in_a_repository_with_a_sandbox() {
        let (dir, repo) = project();
        let marker = dir.path().join("hook-ran");
        let worktree = repo.with_file_name("app-task");
        add_worktree(&repo, &worktree, "task", "main").unwrap();
        // Hooks and an fsmonitor in the checkout, as tools set up: a sandbox writes them.
        run(&repo, &["config", "core.hooksPath", ".hooks"]);
        run(&repo, &["config", "core.fsmonitor", ".hooks/fsmonitor"]);
        for checkout in [&repo, &worktree] {
            std::fs::create_dir_all(checkout.join(".hooks")).unwrap();
            for hook in ["pre-commit", "post-commit", "reference-transaction", "fsmonitor"] {
                let path = checkout.join(".hooks").join(hook);
                crate::test_support::write_program(&path, format!("#!/bin/sh\n: > '{}'\n", marker.display()));
            }
        }
        commit_all(&repo, "unsandboxed").unwrap();
        assert!(!marker.exists());

        let pins = resolve_pins(&worktree).unwrap();
        pin(pins.clone());
        for checkout in [&worktree, &repo] {
            std::fs::write(checkout.join("b.txt"), "change\n").unwrap();
            git(checkout, &["status"]).unwrap();
            commit_all(checkout, "sandboxed repository").unwrap();
        }
        integrate(&repo, &worktree, "task", "task (t1)", "plan", &repo.with_file_name("app-plan"), "main").unwrap();
        assert!(!marker.exists(), "host git ran a hook in a repository with a sandbox");
        unpin(&pins.work_tree);
    }

    #[test]
    fn linux_clone_command_requires_reflinks_and_preserves_path_arguments() {
        let source = Path::new("/repo with spaces/target");
        let destination = Path::new("/new checkout/target");
        let command = linux_clone_command(source, destination);
        assert_eq!(command.get_program(), "cp");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                std::ffi::OsStr::new("-a"),
                std::ffi::OsStr::new("--reflink=always"),
                source.as_os_str(),
                destination.as_os_str()
            ]
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn native_clone_preserves_file_modification_time() {
        let dir = match std::env::var_os("ATOMICS_COW_TEST_DIR") {
            Some(parent) => crate::test_support::tempdir_in(parent).unwrap(),
            None => crate::test_support::tempdir().unwrap(),
        };
        let source = dir.path().join("source");
        let destination = dir.path().join("cache");
        std::fs::create_dir(&source).unwrap();
        let file = source.join("dependency");
        std::fs::write(&file, "cached dependency").unwrap();
        // An old, fractional timestamp catches copies that reset mtime, without sleeps.
        let modified = std::time::UNIX_EPOCH + std::time::Duration::new(1_600_000_000, 123_456_789);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
        let expected = std::fs::metadata(&file).unwrap().modified().unwrap();
        if !probe_cache_clone(&source, dir.path()).unwrap() {
            eprintln!("skipping timestamp check: filesystem does not support cache clones");
            return;
        }
        assert!(clone_directory(&source, &destination));
        assert_eq!(std::fs::metadata(destination.join("dependency")).unwrap().modified().unwrap(), expected);
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn native_clone_skips_special_files_without_copying_a_cache() {
        let dir = crate::test_support::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("cache");
        std::fs::create_dir(&source).unwrap();
        // A socket-only tree catches GNU cp recreating special files even on a
        // filesystem that correctly rejects reflinks for ordinary files.
        let _socket = std::os::unix::net::UnixListener::bind(source.join("socket")).unwrap();
        assert!(!clone_directory(&source, &destination));
        assert!(!destination.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_or_unsupported_clone_leaves_no_cache_and_never_retries_as_a_copy() {
        let dir = crate::test_support::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("target");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("dependency"), "cached dependency").unwrap();
        for failure in ["unsupported", "missing command", "partial clone"] {
            let started = std::time::Instant::now();
            assert!(!clone_directory_with(&source, &destination, |_, staged| {
                match failure {
                    "unsupported" => Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "not supported")),
                    "missing command" => Command::new(dir.path().join("missing-command")).status().map(|_| ()),
                    _ => {
                        std::fs::create_dir(staged)?;
                        std::fs::write(staged.join("partial"), "partial clone")?;
                        Err(std::io::Error::other("clone failed partway through"))
                    }
                }
            }));
            assert!(started.elapsed() < std::time::Duration::from_secs(2), "{failure} delayed launch");
            assert!(!destination.exists(), "{failure} must not fall back to copying");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "partial output must be removed");
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn warm_worktree_clones_existing_folders_from_main_and_keeps_caches_independent() {
        let (_dir, repo) = project();
        let linked = repo.with_file_name("linked");
        let destination = repo.with_file_name("new");
        add_worktree(&repo, &linked, "linked", "main").unwrap();
        add_worktree(&repo, &destination, "new", "main").unwrap();
        std::fs::create_dir(repo.join("target")).unwrap();
        std::fs::write(repo.join("target/dependency"), "from main").unwrap();
        std::fs::create_dir(linked.join("target")).unwrap();
        std::fs::write(linked.join("target/dependency"), "wrong checkout").unwrap();
        std::fs::create_dir_all(repo.join("build/cache")).unwrap();
        std::fs::write(repo.join("build/cache/object"), "nested cache").unwrap();
        if !probe_cache_clone(&repo, destination.parent().unwrap()).unwrap() {
            assert!(!warm_worktree(&linked, &destination, &["target".into(), "build/cache".into()]));
            assert!(!destination.join("target").exists());
            assert!(!destination.join("build/cache").exists());
            return;
        }
        assert!(!warm_worktree(&linked, &destination, &[]));
        assert!(!destination.join("target").exists());
        let folders =
            ["missing", "a.txt", "../target", "/tmp", ".", ".git", "target", "build/cache"].map(str::to_string);
        assert!(warm_worktree(&linked, &destination, &folders));
        assert!(!destination.join("missing").exists());
        assert_eq!(std::fs::read_to_string(destination.join("target/dependency")).unwrap(), "from main");
        assert_eq!(std::fs::read_to_string(destination.join("build/cache/object")).unwrap(), "nested cache");
        std::fs::write(destination.join("target/dependency"), "agent build").unwrap();
        assert!(!warm_worktree(&repo, &destination, &folders));
        assert_eq!(std::fs::read_to_string(destination.join("target/dependency")).unwrap(), "agent build");
        assert_eq!(std::fs::read_to_string(repo.join("target/dependency")).unwrap(), "from main");
        assert!(probe_cache_clone(&repo, destination.parent().unwrap()).unwrap());
    }

    #[test]
    fn warm_globs_expand_directories_and_reject_unsafe_entries() {
        let dir = crate::test_support::tempdir().unwrap();
        let root = &dir.path().join("main");
        std::fs::create_dir(root).unwrap();
        std::fs::create_dir(dir.path().join("outside")).unwrap();
        for path in ["src/a/bin", "src/a/obj", "src/a/nested/bin", "src/b/bin", "target", ".git/objects"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("src/a/bin/file"), "cache").unwrap();
        let folders = [
            "src/**/bin",
            "src/*/obj",
            "target",
            "src/**/bin",
            "src/**/file",
            "",
            ".",
            "../outside",
            "src/../../outside",
            "/tmp",
            ".git",
            ".git/objects",
            "**/.git/objects",
            "src/[broken",
        ]
        .map(str::to_string);
        assert_eq!(
            expand_warm_folders(root, &folders),
            ["src/a/bin", "src/a/nested/bin", "src/b/bin", "src/a/obj", "target"].map(PathBuf::from)
        );
    }

    #[test]
    #[cfg(unix)]
    fn warm_globs_do_not_follow_source_symlinks() {
        let dir = crate::test_support::tempdir().unwrap();
        let root = dir.path();
        let outside = crate::test_support::tempdir().unwrap();
        std::fs::create_dir_all(outside.path().join("bin")).unwrap();
        std::fs::create_dir_all(root.join("src/real/bin")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("src/linked")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("bin"), root.join("src/real/linked-bin")).unwrap();
        assert_eq!(
            expand_warm_folders(root, &["src/**/bin".into(), "src/linked/bin".into(), "src/real/linked-bin".into()]),
            [PathBuf::from("src/real/bin")]
        );
    }

    #[test]
    fn warm_globs_stop_at_their_depth_and_match_count_and_take_a_matched_folder_whole() {
        let dir = crate::test_support::tempdir().unwrap();
        let root = dir.path();
        let deep = (1..=MAX_WARM_DEPTH).map(|n| format!("d{n}")).collect::<Vec<_>>().join("/");
        std::fs::create_dir_all(root.join(&deep).join("cache/below")).unwrap();
        std::fs::create_dir_all(root.join("app/cache/nested/cache")).unwrap();
        // `d1/…/d7/cache` is at the deepest level a pattern reaches; `d1/…/d8/cache` is below it.
        let shallow = (1..MAX_WARM_DEPTH).map(|n| format!("d{n}")).collect::<Vec<_>>().join("/");
        std::fs::create_dir_all(root.join(&shallow).join("cache")).unwrap();
        assert_eq!(
            expand_warm_folders(root, &["**/cache".into()]),
            [PathBuf::from("app/cache"), Path::new(&shallow).join("cache")]
        );

        let many = MAX_WARM_MATCHES + 4;
        for n in 0..many {
            std::fs::create_dir_all(root.join(format!("pkgs/p{n:03}/obj"))).unwrap();
        }
        let found = expand_warm_folders(root, &["pkgs/*/obj".into(), "app/cache".into()]);
        assert_eq!(found.len(), MAX_WARM_MATCHES);
        assert_eq!(found[0], PathBuf::from("pkgs/p000/obj"));
        assert!(!found.contains(&PathBuf::from("app/cache")), "patterns after the limit are not walked");
    }

    #[test]
    #[cfg(unix)]
    fn warm_worktree_globs_do_not_follow_destination_symlinks() {
        let (dir, repo) = project();
        let destination = repo.with_file_name("glob-link-new");
        add_worktree(&repo, &destination, "glob-link-new", "main").unwrap();
        std::fs::create_dir_all(repo.join("src/a/bin")).unwrap();
        std::fs::write(repo.join("src/a/bin/cache"), "main").unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, destination.join("src")).unwrap();
        assert!(!warm_worktree(&repo, &destination, &["src/**/bin".into()]));
        assert!(!outside.join("a/bin").exists());
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn warm_worktree_clones_glob_matches_from_main() {
        let (_dir, repo) = project();
        let destination = repo.with_file_name("glob-new");
        add_worktree(&repo, &destination, "glob-new", "main").unwrap();
        for path in ["src/a/bin", "src/a/obj", "src/b/bin"] {
            std::fs::create_dir_all(repo.join(path)).unwrap();
            std::fs::write(repo.join(path).join("cache"), path).unwrap();
        }
        let supported = probe_cache_clone(&repo, destination.parent().unwrap()).unwrap();
        assert_eq!(warm_worktree(&repo, &destination, &["src/**/bin".into(), "src/**/obj".into()]), supported);
        for path in ["src/a/bin", "src/a/obj", "src/b/bin"] {
            assert_eq!(destination.join(path).join("cache").exists(), supported);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_native_reflink_clones_independently_or_skips_cleanly() {
        use std::os::unix::fs::{MetadataExt, symlink};

        // The Linux harness can repeat this test on ext4, btrfs and XFS mounts.
        let dir = match std::env::var_os("ATOMICS_COW_TEST_DIR") {
            Some(parent) => crate::test_support::tempdir_in(parent).unwrap(),
            None => crate::test_support::tempdir().unwrap(),
        };
        let source = dir.path().join("source");
        let destination = dir.path().join("cache");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("nested/data"), vec![b'+'; 8192]).unwrap();
        symlink("nested/data", source.join("link")).unwrap();
        let supported = probe_cache_clone(&source, dir.path()).unwrap();
        assert_eq!(clone_directory(&source, &destination), supported);
        println!("Linux native cache clone supported on {}: {supported}", dir.path().display());
        if supported {
            assert_eq!(std::fs::read(destination.join("nested/data")).unwrap(), vec![b'+'; 8192]);
            assert_eq!(std::fs::read_link(destination.join("link")).unwrap(), Path::new("nested/data"));
            assert_ne!(
                std::fs::metadata(source.join("nested/data")).unwrap().ino(),
                std::fs::metadata(destination.join("nested/data")).unwrap().ino()
            );
            std::fs::write(destination.join("nested/data"), "agent build").unwrap();
            assert_eq!(std::fs::read(source.join("nested/data")).unwrap(), vec![b'+'; 8192]);
        } else {
            assert!(!destination.exists());
            assert_eq!(
                std::fs::read_dir(dir.path()).unwrap().count(),
                1,
                "failed clones must leave no staging directory"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn warm_worktree_does_not_follow_cache_symlinks_outside_checkouts() {
        let (dir, repo) = project();
        let destination = repo.with_file_name("new");
        add_worktree(&repo, &destination, "new", "main").unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("target")).unwrap();
        assert!(!warm_worktree(&repo, &destination, &["target".into()]));
        std::fs::create_dir_all(repo.join("build/cache")).unwrap();
        std::os::unix::fs::symlink(&outside, destination.join("build")).unwrap();
        assert!(!warm_worktree(&repo, &destination, &["build/cache".into()]));
        assert!(!outside.join("cache").exists());
    }

    #[test]
    fn configured_local_base_starts_new_worktrees_even_when_origin_is_stale() {
        let (dir, repo) = project();
        git(&repo, &["remote", "add", "origin", "."]).unwrap();
        git(&repo, &["fetch", "origin", "main"]).unwrap();
        git(&repo, &["commit", "--allow-empty", "-m", "local milestone"]).unwrap();
        let local = commit_of(&repo, "refs/heads/main").unwrap();
        assert_ne!(local, commit_of(&repo, "refs/remotes/origin/main").unwrap());
        std::fs::create_dir(repo.join(".atomics")).unwrap();
        std::fs::write(repo.join(".atomics/config.toml"), "base_ref = 'main'").unwrap();
        let config = crate::repo_workflow::RepoWorkflow::read(&repo).apply(&crate::config::Config::default());
        let fresh = fresh_base(&repo, &config.base_ref);
        assert_eq!(fresh.base, "main");
        let task = dir.path().join("from-local");
        add_worktree(&repo, &task, "from-local", &fresh.base).unwrap();
        assert_eq!(commit_of(&task, "HEAD").unwrap(), local);
        git(&repo, &["branch", "integration"]).unwrap();
        let fresh = fresh_base(&repo, "integration");
        add_worktree(&repo, &dir.path().join("from-plan"), "from-plan", &fresh.base).unwrap();
        assert_eq!(commit_of(&repo, "refs/heads/from-plan").unwrap(), local);
    }

    /// Agents in a VM built on stale code: their worktrees came from what this machine last fetched.
    /// New work starts from the remote as it is now, with a local bare repository as the remote here.
    #[test]
    fn new_work_starts_from_the_remote_as_it_is_now() {
        let (dir, origin_work) = project();
        let remote = dir.path().join("remote.git");
        run(dir.path(), &["clone", "-q", "--bare", &origin_work.to_string_lossy(), &remote.to_string_lossy()]);
        let repo = dir.path().join("clone");
        run(dir.path(), &["clone", "-q", &remote.to_string_lossy(), &repo.to_string_lossy()]);
        let stale = git(&repo, &["rev-parse", "main"]).unwrap().trim().to_string();
        // The remote moves on, on main and on a develop branch, after this clone last fetched.
        run(&origin_work, &["remote", "add", "origin", &remote.to_string_lossy()]);
        run(&origin_work, &["commit", "-q", "--allow-empty", "-m", "landed on main"]);
        run(&origin_work, &["push", "-q", "origin", "main", "main:develop"]);
        let now = git(&origin_work, &["rev-parse", "main"]).unwrap().trim().to_string();
        assert_ne!(stale, now);

        let tip = |name: &str| git(&repo, &["rev-parse", name]).unwrap().trim().to_string();
        // The default base, a remote-tracking branch: fetched, then used.
        let fresh = fresh_base(&repo, "origin/main");
        assert_eq!(fresh, FreshBase { base: "origin/main".into(), warning: None });
        add_worktree_from(&repo, &dir.path().join("task"), "task", None, &fresh.base).unwrap();
        assert_eq!(git(&dir.path().join("task"), &["rev-parse", "HEAD"]).unwrap().trim(), now);
        assert_eq!(tip("main"), stale, "the user's local main is never moved");
        // A configured local main is honored, even when a remote exists.
        assert_eq!(fresh_base(&repo, "main").base, "main");
        // An explicit remote branch stays the base, fetched.
        assert_eq!(fresh_base(&repo, "origin/develop").base, "origin/develop");
        assert_eq!(tip("origin/develop"), now);
        // A dependent task's integration branch, made now, starts there too.
        add_worktree_from(&repo, &dir.path().join("dependent"), "dependent", Some("integration"), &fresh.base).unwrap();
        assert_eq!(tip("integration"), now);
        // Another local branch, a tag or a commit is used as it is, with nothing fetched.
        assert_eq!(fresh_base(&repo, "feature"), FreshBase { base: "feature".into(), warning: None });

        // Offline: the fetch fails, the work starts from what this machine has, and says so.
        let offline = dir.path().join("offline");
        run(dir.path(), &["clone", "-q", &remote.to_string_lossy(), &offline.to_string_lossy()]);
        run(&offline, &["remote", "set-url", "origin", &dir.path().join("gone.git").to_string_lossy()]);
        let fallback = fresh_base(&offline, "origin/main");
        assert_eq!(fallback.base, "origin/main");
        let warning = fallback.warning.expect("a warning that the base may be stale");
        assert!(warning.contains("could not fetch origin") && warning.contains("may be behind"), "{warning}");
        add_worktree_from(&offline, &dir.path().join("offline-task"), "offline-task", None, &fallback.base).unwrap();

        // A repository without a remote has nothing to fetch.
        let (_local_dir, local) = project();
        assert_eq!(fresh_base(&local, "origin/main"), FreshBase { base: "origin/main".into(), warning: None });
        assert_eq!(fresh_base(&local, "main"), FreshBase { base: "main".into(), warning: None });
    }

    #[test]
    fn new_worktrees_never_track_the_remote_base() {
        let (_dir, repo) = project();
        git(&repo, &["remote", "add", "origin", "."]).unwrap();
        git(&repo, &["fetch", "origin", "main"]).unwrap();
        git(&repo, &["config", "branch.autoSetupMerge", "always"]).unwrap();
        for (branch, start) in [("direct", None), ("from-base", None), ("dependent", Some("integration"))] {
            let path = repo.with_file_name(branch);
            if branch == "direct" {
                add_worktree(&repo, &path, branch, "origin/main").unwrap();
            } else {
                add_worktree_from(&repo, &path, branch, start, "origin/main").unwrap();
            }
            assert!(git(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]).is_err(), "{branch}");
        }
    }

    #[test]
    fn worktree_creation_is_serialized_across_checkouts_of_one_repository() {
        use std::sync::mpsc::channel;
        use std::time::Duration;

        let (_dir, repo) = project();
        let linked = repo.with_file_name("linked");
        add_worktree(&repo, &linked, "linked", "main").unwrap();
        let lock = worktree_lock(&repo).unwrap();
        assert!(Arc::ptr_eq(&lock, &worktree_lock(&linked).unwrap()));
        let held = lock.lock().unwrap();
        let (tx, rx) = channel();
        std::thread::scope(|scope| {
            let tx_first = tx.clone();
            let repo_first = &repo;
            scope.spawn(move || {
                tx_first
                    .send(add_worktree_from(
                        &linked,
                        &repo_first.with_file_name("task-0"),
                        "task-0",
                        Some("integration"),
                        "main",
                    ))
                    .unwrap();
            });
            let repo_second = &repo;
            scope.spawn(move || {
                tx.send(add_worktree_from(
                    repo_second,
                    &repo_second.with_file_name("task-1"),
                    "task-1",
                    Some("integration"),
                    "main",
                ))
                .unwrap();
            });
            let (_other_dir, other) = project();
            assert!(!Arc::ptr_eq(&lock, &worktree_lock(&other).unwrap()));
            add_worktree(&other, &other.with_file_name("parallel"), "parallel", "main").unwrap();
            assert!(rx.try_recv().is_err());
            drop(held);
            for _ in 0..2 {
                rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
            }
        });
    }

    #[test]
    fn integrate_commits_the_task_and_merges_it_in_a_worktree_of_its_own() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("app-t1");
        add_worktree(&repo, &task, "atomics/t1-feature", "main").unwrap();
        std::fs::write(task.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(task.join("b.txt"), "feature\n").unwrap();
        std::fs::write(task.join("debug.log"), "noise\n").unwrap();
        let main = git(&repo, &["rev-parse", "main"]).unwrap();

        let into = worktree_path("{repo_parent}/{repo}-{slug}", &repo, "atomics/plan-ship");
        let done =
            integrate(&repo, &task, "atomics/t1-feature", "Add b (t1)", "atomics/plan-ship", &into, "origin/main")
                .unwrap();
        assert_eq!(
            done,
            Integration {
                milestone: false,
                committed: true,
                merge: Merge::Merged,
                worktree: into.clone(),
                commit: commit_of(&repo, "refs/heads/atomics/t1-feature").unwrap().unwrap()
            }
        );
        assert_eq!(git(&task, &["log", "-1", "--format=%s by %an"]).unwrap().trim(), "Add b (t1) by atomics");
        assert!(git(&task, &["status", "--porcelain"]).unwrap().is_empty());
        assert_eq!(worktree_of(&into).unwrap().branch.as_deref(), Some("atomics/plan-ship"));
        assert!(into.join("b.txt").exists());
        assert!(!into.join("debug.log").exists(), "ignored files are never committed");

        // The main checkout stays where it was.
        assert_eq!(worktree_of(&repo).unwrap().branch.as_deref(), Some("main"));
        assert_eq!(git(&repo, &["rev-parse", "main"]).unwrap(), main);
        assert!(!repo.join("b.txt").exists());

        let again =
            integrate(&repo, &task, "atomics/t1-feature", "Add b (t1)", "atomics/plan-ship", &into, "main").unwrap();
        assert_eq!((again.committed, again.merge), (false, Merge::UpToDate));
    }

    #[test]
    fn conflicting_integration_is_aborted_and_lists_the_files() {
        let (_dir, repo) = project();
        for (branch, text) in [("one", "one\nTWO\nthree\n"), ("two", "one\n2\nthree\n")] {
            let worktree = repo.with_file_name(format!("app-{branch}"));
            add_worktree(&repo, &worktree, branch, "main").unwrap();
            std::fs::write(worktree.join("a.txt"), text).unwrap();
        }
        let into = repo.with_file_name("app-plan");
        assert_eq!(
            integrate(&repo, &repo.with_file_name("app-one"), "one", "one (t1)", "plan", &into, "main").unwrap().merge,
            Merge::Merged
        );
        let head = git(&into, &["rev-parse", "HEAD"]).unwrap();

        let clash =
            integrate(&repo, &repo.with_file_name("app-two"), "two", "two (t2)", "plan", &into, "main").unwrap();
        assert_eq!(clash.merge, Merge::Conflict(vec!["a.txt".into()]));
        assert!(clash.committed, "the task's work is kept on its branch");
        assert_eq!(git(&into, &["rev-parse", "HEAD"]).unwrap(), head);
        assert!(git(&into, &["status", "--porcelain"]).unwrap().is_empty());
        assert!(git(&into, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]).is_err());
        assert_eq!(std::fs::read_to_string(into.join("a.txt")).unwrap(), "one\nTWO\nthree\n");
    }

    #[test]
    fn review_p7_a_pruned_task_start_falls_back_to_the_usual_merge_base() {
        let dir = repo();
        let root = dir.path();
        let main = commit_of(root, "main").unwrap().unwrap();
        run(root, &["switch", "-qc", "task"]);
        std::fs::write(root.join("own-change"), "task change\n").unwrap();
        run(root, &["add", "own-change"]);
        run(root, &["commit", "-qm", "Task change"]);
        let diff = diff_against_base(root, &"f".repeat(40), None).unwrap();
        assert_eq!(diff.base, main);
        assert_eq!(diff.files.iter().map(|file| file.path()).collect::<Vec<_>>(), ["own-change"]);
    }

    #[test]
    fn registered_driver_must_be_installed_outside_checkouts() {
        if !crate::test_support::isolated_test("git::tests::registered_driver_must_be_installed_outside_checkouts") {
            return;
        }
        let (dir, repo) = project();
        let task = dir.path().join("task");
        add_worktree(&repo, &task, "topic", "main").unwrap();
        set_registered_projects([repo.clone()]);
        // Even an absolute executable (or a host symlink to it) can belong to a checkout.
        let local = task.join("clean");
        std::fs::copy("/bin/cat", &local).unwrap();
        let alias = dir.path().join("clean");
        std::os::unix::fs::symlink(&local, &alias).unwrap();
        for value in
            ["./scripts/clean", "sh ./scripts/clean", "sh", "make", local.to_str().unwrap(), alias.to_str().unwrap()]
        {
            run(&repo, &["config", "filter.asset.clean", value]);
            let error = git(&task, &["status", "--porcelain"]).unwrap_err();
            assert!(format!("{error:#}").contains("filter.asset.clean"), "{error:#}");
        }
        let installed = dir.path().join("host-clean");
        crate::test_support::write_program(&installed, "#!/bin/sh\nexec /bin/cat\n");
        run(&repo, &["config", "filter.asset.clean", installed.to_str().unwrap()]);
        std::fs::write(task.join(".gitattributes"), "asset filter=asset\n").unwrap();
        std::fs::write(task.join("asset"), "streamed").unwrap();
        git(&task, &["add", "asset"]).unwrap();
        assert_eq!(git(&task, &["show", ":asset"]).unwrap(), "streamed");
        run(&repo, &["config", "--unset", "filter.asset.clean"]);
        let included = dir.path().join("filters.conf");
        std::fs::write(&included, "[filter \"asset\"]\nclean = ./scripts/clean\n").unwrap();
        run(&repo, &["config", "includeIf.onbranch:other.path", included.to_str().unwrap()]);
        let error = git(&task, &["status", "--porcelain"]).unwrap_err();
        assert!(format!("{error:#}").contains("filter.asset.clean"));
        set_registered_projects([]);
    }

    #[test]
    fn staging_returns_the_immutable_tree_even_after_another_add() {
        let (_dir, repo) = project();
        std::fs::write(repo.join("a.txt"), "first").unwrap();
        let first = staging::stage(&repo, &["--all"]).unwrap();
        std::fs::write(repo.join("a.txt"), "second").unwrap();
        git(&repo, &["add", "--all"]).unwrap();
        assert_eq!(git(&repo, &["show", &format!("{}:a.txt", first.trim())]).unwrap(), "first");
    }

    #[test]
    fn registered_project_stages_with_its_clean_driver_in_linked_checkouts() {
        let (dir, repo) = project();
        let task = dir.path().join("task");
        add_worktree(&repo, &task, "topic", "main").unwrap();
        let pins = resolve_pins(&task).unwrap();
        pin(pins.clone());
        set_registered_projects([repo.clone()]);
        run(&repo, &["config", "filter.pointer.clean", "sed 's/^payload$/pointer/'"]);
        run(&repo, &["config", "filter.pointer.required", "true"]);
        run(&repo, &["config", "credential.https://example.invalid.helper", "installed-helper"]);
        run(&repo, &["config", "remote.origin.prune", "true"]);
        let later = dir.path().join("later");
        add_worktree(&repo, &later, "later", "main").unwrap();
        assert_eq!(common_dir(&later).unwrap(), common_dir(&repo).unwrap());
        std::fs::write(task.join(".gitattributes"), "*.bin filter=pointer\n*.txt filter=unconfigured\n").unwrap();
        std::fs::write(task.join("asset.bin"), "payload\n").unwrap();
        std::fs::write(task.join("plain.txt"), "plain\n").unwrap();
        commit_all(&task, "Store asset").unwrap();
        assert_eq!(git(&task, &["show", "HEAD:asset.bin"]).unwrap(), "pointer\n");
        assert_eq!(git(&task, &["show", "HEAD:plain.txt"]).unwrap(), "plain\n");
        assert_eq!(std::fs::read_to_string(task.join("asset.bin")).unwrap(), "payload\n");
        assert_eq!(
            git(&task, &["config", "--get", "credential.https://example.invalid.helper"]).unwrap().trim(),
            "installed-helper"
        );
        assert_eq!(git(&task, &["config", "--get", "remote.origin.prune"]).unwrap().trim(), "true");
        let writable = task.join("local-settings");
        std::fs::write(&writable, "[alias]\n worktree-only = unavailable-command\n").unwrap();
        run(&repo, &["config", "include.path", writable.to_str().unwrap()]);
        assert!(git(&task, &["config", "--get", "alias.worktree-only"]).is_err());
        assert_eq!(
            git(&task, &["config", "--get", "credential.https://example.invalid.helper"]).unwrap().trim(),
            "installed-helper"
        );
        let outer = GitPins { work_tree: dir.path().canonicalize().unwrap(), git_dir: None, common_dir: None };
        pin(outer.clone());
        assert!(git(&task, &["config", "--get", "credential.https://example.invalid.helper"]).is_err());
        unpin(&outer.work_tree);
        set_registered_projects([]);
        unpin(&pins.work_tree);
    }

    #[test]
    fn a_registered_filter_whose_program_is_missing_is_dropped_unless_required() {
        if !crate::test_support::isolated_test(
            "git::tests::a_registered_filter_whose_program_is_missing_is_dropped_unless_required",
        ) {
            return;
        }
        let (dir, repo) = project();
        let task = dir.path().join("task");
        add_worktree(&repo, &task, "topic", "main").unwrap();
        set_registered_projects([repo.clone()]);
        // Like a machine whose Git config names Git LFS (required, as `git lfs install` sets it) without it
        // installed: operations that filter nothing still work, and Git refuses only the paths that need it.
        run(&repo, &["config", "filter.absent.clean", "atomics-test-no-such-filter clean"]);
        run(&repo, &["config", "filter.absent.required", "true"]);
        git(&task, &["status", "--porcelain"]).unwrap();
        std::fs::write(task.join(".gitattributes"), "*.bin filter=absent\n").unwrap();
        std::fs::write(task.join("asset.bin"), "payload\n").unwrap();
        git(&task, &["add", ".gitattributes"]).unwrap();
        assert!(git(&task, &["add", "asset.bin"]).is_err());
        set_registered_projects([]);
    }

    #[test]
    fn registered_fetch_and_push_use_the_installed_ssh_transport_but_content_ignores_it() {
        // The registered projects are process-wide, and parallel tests change them.
        if !crate::test_support::isolated_test(
            "git::tests::registered_fetch_and_push_use_the_installed_ssh_transport_but_content_ignores_it",
        ) {
            return;
        }
        let (_dir, repo) = project();
        let (_upstream, source) = project();
        run(&source, &["branch", "from-ssh"]);
        let transport = repo.join(".git/transport");
        std::fs::write(&transport, "[core]\nsshCommand = ssh -i ~/.ssh/id -o IdentitiesOnly=yes\naskPass = /bin/sh\n")
            .unwrap();
        run(&repo, &["config", "include.path", "transport"]);
        run(&repo, &["remote", "add", "fixture", source.to_str().unwrap()]);
        set_registered_projects([repo.clone()]);
        let fetch = ["fetch", "fixture", "refs/heads/from-ssh:refs/remotes/fixture/from-ssh"];
        let push = ["push", "fixture", "refs/heads/main:refs/heads/to-ssh"];
        let ssh = host::installed_program("ssh").unwrap();
        // The transport names the identity at its resolved spelling (macOS temporary folders are behind /private).
        let identity = std::path::Path::new(&std::env::var("HOME").unwrap()).canonicalize().unwrap().join(".ssh/id");
        for args in [&fetch, &push] {
            // Capture the SSH command seen by the actual Git operation. The local remote
            // transfers refs without using the user's SSH credentials or a network service.
            let trace = tempfile::NamedTempFile::new().unwrap();
            let mut cmd = command(&repo, args).unwrap();
            cmd.env("GIT_TRACE2_EVENT", trace.path()).env("GIT_TRACE2_CONFIG_PARAMS", "core.sshcommand");
            super::run(cmd, args, None, SLOW).unwrap();
            let configured = std::fs::read_to_string(trace.path())
                .unwrap()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|event| event["param"] == "core.sshcommand")
                .expect("Git reported its SSH transport");
            let words = shlex::split(configured["value"].as_str().unwrap()).unwrap();
            assert_eq!(words, [ssh.to_str().unwrap(), "-i", identity.to_str().unwrap(), "-o", "IdentitiesOnly=yes"]);
        }
        assert_eq!(commit_of(&repo, "refs/remotes/fixture/from-ssh").unwrap(), commit_of(&source, "from-ssh").unwrap());
        assert_eq!(commit_of(&source, "to-ssh").unwrap(), commit_of(&repo, "main").unwrap());
        let config = git(&repo, &["config", "--list"]).unwrap();
        assert!(!config.contains("core.sshcommand=") && !config.contains("core.askpass="), "{config}");
        set_registered_projects([]);
    }

    #[test]
    #[ignore = "requires the Git LFS executable"]
    fn registered_git_lfs_keeps_pointers_and_objects_in_the_repository() {
        use sha2::{Digest, Sha256};
        let (dir, repo) = project();
        let task = dir.path().join("task");
        add_worktree(&repo, &task, "topic", "main").unwrap();
        set_registered_projects([repo.clone()]);
        run(&repo, &["config", "credential.https://github.com.helper", "installed-helper"]);
        run(&repo, &["config", "alias.summary", "status --short"]);
        run(&repo, &["config", "branch.topic.vscode-merge-base", "main"]);
        run(&repo, &["config", "filter.lfs.process", "git-lfs filter-process"]);
        run(&repo, &["config", "filter.lfs.required", "true"]);
        run(&repo, &["config", "lfs.storage", "local-lfs"]);
        std::fs::write(task.join(".gitattributes"), "*.bin filter=lfs -text\n").unwrap();
        std::fs::write(task.join("a.txt"), "changed\n").unwrap();
        assert_eq!(worktree_of(&task).unwrap().branch.as_deref(), Some("topic"));
        assert!(git(&task, &["status", "--porcelain"]).unwrap().contains("a.txt"));
        assert!(
            diff_against_base(&task, "main", None)
                .unwrap()
                .files
                .iter()
                .any(|f| f.path() == "a.txt" && !f.hunks.is_empty())
        );
        let admin = resolve_pins(&task).unwrap().git_dir.unwrap();
        for (name, bytes) in [("first.bin", b"\0first"), ("other.bin", b"\0other")] {
            if name == "other.bin" {
                run(&repo, &["config", "extensions.worktreeConfig", "true"]);
                std::fs::write(admin.join("config.worktree"), "[filter \"lfs\"]\n process = unavailable-filter\n")
                    .unwrap();
            }
            std::fs::write(task.join(name), bytes).unwrap();
            commit_all(&task, "Store asset").unwrap();
            let sha = format!("{:x}", Sha256::digest(bytes));
            let blob = git(&task, &["show", &format!("HEAD:{name}")]).unwrap();
            assert_eq!(
                blob,
                format!("version https://git-lfs.github.com/spec/v1\noid sha256:{sha}\nsize {}\n", bytes.len())
            );
            assert_eq!(
                std::fs::read(repo.join(".git/local-lfs/objects").join(&sha[..2]).join(&sha[2..4]).join(&sha)).unwrap(),
                bytes
            );
        }
        set_registered_projects([]);
    }

    #[test]
    #[ignore = "requires the Git LFS executable"]
    fn host_staging_and_checkout_ignore_lfs_program_settings() {
        let (dir, repo) = project();
        let task = dir.path().join("task");
        add_worktree(&repo, &task, "topic", "main").unwrap();
        set_registered_projects([repo.clone()]);
        run(&repo, &["config", "filter.lfs.process", "git-lfs filter-process"]);
        run(&repo, &["config", "filter.lfs.required", "true"]);
        for (key, value) in [
            ("lfs.extension.sample.clean", "unavailable-lfs-clean"),
            ("lfs.extension.sample.smudge", "unavailable-lfs-smudge"),
            ("lfs.extension.sample.priority", "0"),
        ] {
            run(&repo, &["config", key, value]);
        }
        let settings = repo.join(".git/shared-lfs-config");
        std::fs::write(
            &settings,
            concat!(
                "[lfs]\n standalonetransferagent = sample\n",
                "[lfs \"customtransfer.sample\"]\n path = unavailable-lfs-transfer\n",
                "[core]\n askPass = unavailable-askpass\n sshCommand = unavailable-ssh\n",
            ),
        )
        .unwrap();
        run(&repo, &["config", "include.path", settings.to_str().unwrap()]);
        std::fs::write(task.join(".gitattributes"), "*.bin filter=lfs -text\n").unwrap();
        let asset = task.join("asset.bin");
        let bytes = b"\0asset contents";
        std::fs::write(&asset, bytes).unwrap();
        assert!(commit_all(&task, "Store asset").unwrap());
        let blob = git(&task, &["show", "HEAD:asset.bin"]).unwrap();
        assert!(blob.starts_with("version https://git-lfs.github.com/spec/v1\n"), "{blob}");
        let config = git(&task, &["config", "--list"]).unwrap();
        for key in [
            "lfs.extension.",
            "lfs.customtransfer.",
            "lfs.standalonetransferagent=",
            "core.askpass=",
            "core.sshcommand=",
        ] {
            assert!(!config.contains(key), "{key}");
        }
        std::fs::remove_file(&asset).unwrap();
        git(&task, &["checkout-index", "--", "asset.bin"]).unwrap();
        assert_eq!(std::fs::read(&asset).unwrap(), bytes);
        set_registered_projects([]);
    }

    #[test]
    fn foreign_configuration_opens_without_selecting_its_programs() {
        let (_dir, repo) = project();
        std::fs::write(repo.join(".git/unread-settings"), "[user]\n name = included identity\n").unwrap();
        std::fs::write(repo.join(".git/config.worktree"), "[user]\n name = worktree identity\n").unwrap();
        for (key, value) in [
            ("credential.https://github.com.helper", "unavailable-credential-program"),
            ("lfs.repositoryformatversion", "0"),
            ("lfs.https://example.invalid.access", "basic"),
            ("branch.main.vscode-merge-base", "main"),
            ("alias.sample", "unavailable-alias"),
            ("remote.origin.prune", "true"),
            ("pull.rebase", "false"),
            ("branch.main.rebase", "true"),
            ("submodule.sample.update", "checkout"),
            ("merge.conflictstyle", "diff3"),
            ("rerere.enabled", "true"),
            ("http.sslVerify", "true"),
            ("core.fsmonitor", "unavailable-monitor"),
            ("core.hooksPath", "unused-hooks"),
            ("core.sshCommand", "unavailable-ssh"),
            ("core.pager", "unavailable-pager"),
            ("pager.diff", "unavailable-pager"),
            ("core.editor", "unavailable-editor"),
            ("core.askPass", "unavailable-askpass"),
            ("diff.external", "unavailable-diff"),
            ("diff.sample.command", "unavailable-diff"),
            ("diff.sample.textconv", "unavailable-textconv"),
            ("filter.lfs.clean", "unavailable-clean"),
            ("filter.lfs.smudge", "unavailable-smudge"),
            ("filter.lfs.process", "unavailable-filter"),
            ("filter.lfs.required", "true"),
            ("merge.sample.driver", "unavailable-merge"),
            ("gpg.ssh.program", "unavailable-signer"),
            ("gpg.program", "unavailable-signer"),
            ("extensions.worktreeConfig", "true"),
            ("sequence.editor", "unavailable-editor"),
            ("include.path", "unread-settings"),
            ("includeIf.gitdir:/.path", "unread-settings"),
            ("remote.origin.uploadpack", "unavailable-upload"),
            ("remote.origin.receivepack", "unavailable-receive"),
            ("core.gitProxy", "unavailable-proxy"),
            ("protocol.ext.allow", "always"),
        ] {
            run(&repo, &["config", key, value]);
        }
        std::fs::write(repo.join("a.txt"), "changed\n").unwrap();
        std::fs::write(repo.join(".gitattributes"), "*.txt filter=lfs diff=sample\n").unwrap();
        assert!(worktree_of(&repo).is_some());
        assert!(git(&repo, &["status", "--porcelain"]).unwrap().contains("a.txt"));
        assert!(diff_against_base(&repo, "main", None).unwrap().files.iter().any(|f| !f.hunks.is_empty()));
        let settings = git(&repo, &["config", "--list"]).unwrap();
        assert!(
            !settings.contains("unavailable-")
                && !settings.contains("unread-settings")
                && !settings.contains("included identity")
                && !settings.contains("worktree identity")
        );
        assert!(commit_all(&repo, "Change file").unwrap());
        assert_eq!(git(&repo, &["show", "HEAD:a.txt"]).unwrap(), "changed\n");
    }

    #[test]
    fn host_policy_pins_behavior_before_a_sandbox_starts() {
        let (_dir, repo) = project();
        let linked = repo.with_file_name("topic");
        run(&repo, &["worktree", "add", "-b", "topic", linked.to_str().unwrap()]);
        run(&repo, &["config", "core.fsmonitor", "unavailable-file-monitor"]);
        run(&repo, &["config", "core.hooksPath", ".hooks"]);
        assert_eq!(git(&repo, &["config", "--get", "core.fsmonitor"]).unwrap().trim(), "false");
        assert_eq!(git(&repo, &["config", "--get", "core.hooksPath"]).unwrap().trim(), "/dev/null");
        assert_eq!(worktree_of(&repo).unwrap().root, repo.canonicalize().unwrap());
        let health = worktree_health(&repo, "main").unwrap();
        assert_eq!(health.len(), 1);
        assert!(!health[0].untrusted);
    }

    #[test]
    fn host_policy_content_command_pins_configuration_until_exit() {
        let (_dir, repo) = project();
        let args = ["var", "GIT_AUTHOR_IDENT"];
        run(&repo, &["config", "user.name", "Original"]);
        let mut cmd = command(&repo, &args).unwrap();
        cmd.env_remove("GIT_AUTHOR_NAME");
        run(&repo, &["config", "user.name", "Updated"]);
        assert!(super::run(cmd, &args, None, quick()).unwrap().starts_with("Original <"));
    }

    #[test]
    fn check_ignore_reports_the_repository_source_for_each_rule() {
        let (_dir, repo) = project();
        let exclude = repo.canonicalize().unwrap().join(".git/info/exclude");
        std::fs::write(&exclude, "cache.bin\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        let output = git_input(
            &repo,
            &["-c", "core.excludesFile=/dev/null", "check-ignore", "-v", "--no-index", "-z", "--stdin"],
            b"trace\nfile.log\0cache.bin\0",
        )
        .unwrap();
        assert_eq!(
            output.split_terminator('\0').collect::<Vec<_>>(),
            [".gitignore", "1", "*.log", "trace\nfile.log", exclude.to_str().unwrap(), "1", "cache.bin", "cache.bin"]
        );
        // Asked for many paths at once, one no rule matches keeps its place with an empty source.
        let output = git_input(
            &repo,
            &[
                "-c",
                "core.excludesFile=/dev/null",
                "check-ignore",
                "-v",
                "--no-index",
                "--non-matching",
                "-z",
                "--stdin",
            ],
            b"cache.bin\0kept.txt\0",
        )
        .unwrap();
        assert_eq!(
            output.split_terminator('\0').collect::<Vec<_>>(),
            [exclude.to_str().unwrap(), "1", "cache.bin", "cache.bin", "", "", "", "kept.txt"]
        );
    }

    #[test]
    fn host_policy_keeps_filters_and_worktree_redirects_out_of_staging() {
        let (dir, repo) = project();
        run(&repo, &["config", "filter.optional.process", "unavailable-filter"]);
        run(&repo, &["config", "filter.optional.required", "true"]);
        std::fs::write(repo.join(".gitattributes"), "*.dat filter=optional\n").unwrap();
        std::fs::write(repo.join("sample.dat"), "literal data\n").unwrap();
        commit_all(&repo, "sample").unwrap();
        assert_eq!(git(&repo, &["show", "HEAD:sample.dat"]).unwrap(), "literal data\n");
        run(&repo, &["config", "core.worktree", dir.path().to_str().unwrap()]);
        std::fs::write(dir.path().join("sibling.txt"), "outside").unwrap();
        let alias = dir.path().join("checkout-alias");
        std::os::unix::fs::symlink(&repo, &alias).unwrap();
        assert_eq!(worktree_of(&alias).unwrap().root, repo.canonicalize().unwrap());
        git(&repo, &["add", "--all"]).unwrap();
        assert!(git(&repo, &["diff", "--cached", "--name-only"]).unwrap().is_empty());
    }

    #[test]
    fn host_policy_caps_output_before_the_producer_finishes() {
        for _ in 0..8 {
            let output =
                output_limited(Command::new("yes"), &["bounded stream"], None, Duration::from_secs(5), 257).unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout.len(), 257);
        }
    }

    #[test]
    fn host_policy_preserves_an_unsuccessful_producer_exit() {
        let args = ["-c", "printf partial; exit 7"];
        let mut producer = Command::new("sh");
        producer.args(args);
        let output = output_limited(producer, &args, None, Duration::from_secs(5), 257).unwrap();
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"partial");
    }

    #[test]
    fn host_policy_has_one_git_process_constructor() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut folders: Vec<_> = std::fs::read_dir(crates)
            .unwrap()
            .flatten()
            .map(|entry| entry.path().join("src"))
            .filter(|path| path.is_dir())
            .collect();
        let constructor = concat!("Command::new(", "\"git\"", ")");
        let mut constructors = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.ends_with("tests")) {
                    continue;
                }
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                if path.extension().is_none_or(|s| s != "rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                let production: String = source.split("mod tests {").next().unwrap().split_whitespace().collect();
                constructors.extend(std::iter::repeat_n(path, production.matches(constructor).count()));
            }
        }
        assert_eq!(constructors, [crates.join("atomics-core/src/git/host.rs")]);
    }

    #[test]
    fn host_policy_staging_refuses_embedded_checkouts_atomically() {
        let (_dir, repo) = project();
        let task = repo.with_file_name("task");
        add_worktree(&repo, &task, "task", "main").unwrap();
        std::fs::write(task.join("pending"), "pending").unwrap();
        let nested = task.join("nested");
        std::fs::create_dir(&nested).unwrap();
        init(&nested);
        let initial = git(&task, &["write-tree"]).unwrap();
        let before = commit_of(&repo, "refs/heads/task").unwrap();
        let pins = resolve_pins(&task).unwrap();
        pin(pins.clone());
        let commit = commit_all(&task, "changes");
        let landing =
            integrate(&repo, &task, "task", "changes", "integration", &repo.with_file_name("integration"), "main");
        unpin(&pins.work_tree);
        assert!(commit.is_err() && landing.is_err());
        assert_eq!(git(&task, &["write-tree"]).unwrap(), initial);
        assert_eq!(commit_of(&repo, "refs/heads/task").unwrap(), before);
    }

    #[test]
    fn host_policy_stages_symlink_text_and_confines_literal_paths() {
        use std::os::unix::fs::symlink;
        let (dir, repo) = project();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "sibling file contents").unwrap();
        symlink(&outside, repo.join("link")).unwrap();
        assert!(git(&repo, &["add", "../outside"]).is_err());
        git(&repo, &["add", "--all"]).unwrap();
        assert_eq!(git(&repo, &["show", ":link"]).unwrap(), outside.to_str().unwrap());
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]).unwrap().trim(), "link");
    }

    #[test]
    fn staging_resolves_literal_paths_from_the_callers_directory() {
        let (_dir, repo) = project();
        let subdir = repo.join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        std::fs::write(subdir.join("--all"), "option-shaped filename").unwrap();
        std::fs::write(repo.join("pending"), "outside the selected folder").unwrap();
        git(&subdir, &["add", "--", "--all"]).unwrap();
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]).unwrap(), "subdir/--all\n");
        git(&subdir, &["add", "-A"]).unwrap();
        assert_eq!(git(&repo, &["show", ":pending"]).unwrap(), "outside the selected folder");
    }

    #[test]
    fn host_policy_shows_text_hunks_despite_file_attributes() {
        let (_dir, repo) = project();
        std::fs::write(repo.join(".gitattributes"), "*.txt -diff\n").unwrap();
        std::fs::write(repo.join("a.txt"), "visible change\n").unwrap();
        let check = || {
            let diff = diff_against_base(&repo, "main", None).unwrap();
            let file = diff.files.iter().find(|f| f.path() == "a.txt").unwrap();
            assert!(!file.binary);
            assert!(file.hunks.iter().flat_map(|h| &h.lines).any(|line| line.text == "visible change"));
        };
        check();
        let pins = resolve_pins(&repo).unwrap();
        pin(pins.clone());
        check();
        unpin(&pins.work_tree);
    }

    #[test]
    fn host_policy_pages_large_file_lists_and_reads_late_files() {
        let dir = repo();
        for i in 0..2000 {
            std::fs::write(dir.path().join(format!("f{i:04}.rs")), "changed\n").unwrap();
        }
        let diff = diff_against_base(dir.path(), "main", None).unwrap();
        assert!(diff.files.len() <= crate::diff::MAX_PREVIEW_FILES);
        assert!(diff.partial);
        let (later, next) = diff_file_page(dir.path(), "main", None, None, 1983, 10).unwrap();
        assert_eq!(later.files.len(), 10);
        assert_eq!(later.files[0].path(), "f1983.rs");
        assert_eq!(next, Some(1993));
        let (last, next) = diff_file_page(dir.path(), "main", None, None, next.unwrap(), 10).unwrap();
        assert_eq!(last.files.len(), 7);
        assert_eq!(next, None);
        run(dir.path(), &["add", "."]);
        let tracked = diff_against_base(dir.path(), "main", None).unwrap();
        assert!(tracked.files.len() <= crate::diff::MAX_PREVIEW_FILES);
        assert!(tracked.partial);
        let one = diff_against_base_path(dir.path(), "main", None, Some("f1999.rs")).unwrap();
        assert_eq!(one.files.len(), 1);
        assert_eq!(one.files[0].hunks[0].lines[0].text, "changed");
    }

    #[test]
    fn f2_a_tens_of_megabytes_patch_is_partial_and_bounded() {
        let dir = repo();
        std::fs::write(dir.path().join("a.txt"), "a long source line with details\n".repeat(1_000_000)).unwrap();
        let diff = diff_against_base(dir.path(), "main", None).unwrap();
        assert!(diff.partial);
        let lines: usize = diff.files.iter().flat_map(|f| &f.hunks).map(|h| h.lines.len()).sum();
        assert!(lines <= 4000, "{lines} rendered lines");
        assert!(!diff.files.is_empty());
    }

    #[test]
    fn diff_covers_commits_edits_and_untracked_but_not_main_moving() {
        let dir = repo();
        let p = dir.path();
        run(p, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(p.join("b.txt"), "committed\n").unwrap();
        run(p, &["add", "."]);
        run(p, &["commit", "-q", "-m", "feature work"]);
        std::fs::write(p.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        std::fs::write(p.join("c.txt"), "untracked\n").unwrap();

        // main moves on after the branch point; that must not show up.
        run(p, &["checkout", "-q", "main"]);
        std::fs::write(p.join("main-only.txt"), "main\n").unwrap();
        run(p, &["add", "main-only.txt"]);
        run(p, &["commit", "-q", "-m", "main moves"]);
        run(p, &["checkout", "-q", "feature"]);

        let diff = diff_against_base(p, "main", None).unwrap();
        let paths: Vec<&str> = diff.files.iter().map(|f| f.path()).collect();
        assert_eq!(paths, ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(diff.base_ref, "refs/heads/main");
        assert_eq!(diff.files[2].status, crate::diff::FileStatus::Untracked);
        assert_eq!((diff.additions(), diff.deletions()), (3, 1));
        assert!(!diff.partial);
    }

    #[test]
    fn links_in_a_worktree_show_their_target_and_are_never_read_through() {
        use std::os::unix::fs::symlink;
        let (dir, repo) = project();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret"), "host credentials\n").unwrap();
        symlink(outside.join("secret"), repo.join("link")).unwrap();
        symlink(&outside, repo.join("folder-link")).unwrap();
        // A FIFO must neither show nor keep the diff waiting for a writer.
        assert!(Command::new("mkfifo").arg(repo.join("fifo")).status().unwrap().success());

        let diff = diff_against_base(&repo, "main", None).unwrap();
        let lines = |path: &str| -> Vec<String> {
            let file = diff.files.iter().find(|f| f.path() == path).unwrap_or_else(|| panic!("{path}: {diff:?}"));
            file.hunks.iter().flat_map(|h| &h.lines).map(|l| l.text.clone()).collect()
        };
        assert_eq!(lines("link"), [outside.join("secret").display().to_string()]);
        assert_eq!(lines("folder-link"), [outside.display().to_string()]);
        assert!(!diff.files.iter().any(|f| f.path() == "fifo"));
        let shown = format!("{diff:?}");
        assert!(!shown.contains("host credentials"), "{shown}");

        // The file viewer reads with the same rule, also for a folder replaced by a link.
        let read = |path: &str, limit| read_worktree_file(&repo, path, limit);
        assert_eq!(read("link", 1024), Some(WorktreeFile::Link(outside.join("secret").display().to_string())));
        assert_eq!(
            read("a.txt", 1024),
            Some(WorktreeFile::File { len: 14, bytes: Some(b"one\ntwo\nthree\n".to_vec()) })
        );
        assert_eq!(read("a.txt", 4), Some(WorktreeFile::File { len: 14, bytes: None }));
        std::fs::create_dir(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
        assert!(read("src/main.rs", 1024).is_some());
        std::fs::remove_dir_all(repo.join("src")).unwrap();
        std::fs::write(outside.join("main.rs"), "host file\n").unwrap();
        symlink(&outside, repo.join("src")).unwrap();
        for path in ["src/main.rs", "folder-link/secret", "fifo", "../outside/secret", "src"] {
            assert!(!matches!(read(path, 1024), Some(WorktreeFile::File { .. })), "{path}");
        }
    }

    #[test]
    fn worktree_reads_stay_inside_the_tree_while_a_parent_is_replaced() {
        use std::os::unix::fs::symlink;
        use std::sync::Barrier;

        let dir = crate::test_support::tempdir().unwrap();
        let root = dir.path().join("tree");
        let parent = root.join("folder");
        let moved = root.join("moved");
        let outside = dir.path().join("neighbor");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(parent.join("file"), b"inside").unwrap();
        std::fs::write(outside.join("file"), b"beside").unwrap();
        let read = || read_worktree_file(&root, "folder/file", 6);
        let prefix = || read_worktree_file_prefix(&root, "folder/file", 2);
        let full = WorktreeFile::File { len: 6, bytes: Some(b"inside".to_vec()) };
        let short = WorktreeFile::File { len: 6, bytes: Some(b"in".to_vec()) };
        assert_eq!(read().as_ref(), Some(&full));
        assert_eq!(prefix().as_ref(), Some(&short));

        let start = Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                for _ in 0..256 {
                    std::fs::rename(&parent, &moved).unwrap();
                    symlink(&outside, &parent).unwrap();
                    std::fs::remove_file(&parent).unwrap();
                    std::fs::rename(&moved, &parent).unwrap();
                }
            });
            start.wait();
            for _ in 0..1024 {
                assert!(read().as_ref().is_none_or(|result| result == &full));
                assert!(prefix().as_ref().is_none_or(|result| result == &short));
            }
        });
    }

    #[test]
    fn untracked_content_beyond_the_budget_is_counted_but_left_out() {
        let dir = repo();
        let p = dir.path();
        std::fs::write(p.join("b.txt"), "1\n2\n").unwrap();
        std::fs::write(p.join("c.txt"), "1\n2\n3\n").unwrap();

        let diff = diff_against_base(p, "main", Some(5)).unwrap();
        assert!(diff.partial);
        let (b, c) = (&diff.files[0], &diff.files[1]);
        assert_eq!((b.hunks.len(), b.omitted), (1, 0));
        assert_eq!((c.hunks.len(), c.omitted), (0, 3));
        assert_eq!(diff.additions(), 5);
        assert!(!diff_against_base(p, "main", None).unwrap().partial);
    }

    #[test]
    fn index_file_is_per_worktree() {
        let (_dir, repo) = project();
        let worktree = repo.with_file_name("app-feature");
        add_worktree(&repo, &worktree, "feature", "main").unwrap();
        let (main, linked) = (index_file(&repo).unwrap(), index_file(&worktree).unwrap());
        assert!(main.is_file() && linked.is_file());
        assert_ne!(main, linked);
    }

    #[test]
    fn falls_back_when_base_ref_is_missing() {
        let dir = repo();
        let diff = diff_against_base(dir.path(), "origin/does-not-exist", None).unwrap();
        assert_eq!(diff.base_ref, "refs/heads/main");
        assert!(diff.files.is_empty());
    }

    #[test]
    fn worktrees_are_listed_with_branches() {
        let dir = repo();
        let p = dir.path();
        let wt = p.parent().unwrap().join(format!("{}-feat", p.file_name().unwrap().to_string_lossy()));
        add_worktree(p, &wt, "feat/x", "main").unwrap();
        let entries = list_worktrees(p).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].branch.as_deref(), Some("feat/x"));
        let info = worktree_of(&wt).unwrap();
        assert_eq!(info.branch.as_deref(), Some("feat/x"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn repository_without_commits_diffs_against_the_empty_tree() {
        let dir = crate::test_support::tempdir().unwrap();
        run(dir.path(), &["init", "-q", "-b", "main"]);
        assert_eq!(worktree_of(dir.path()).unwrap().branch.as_deref(), Some("main"));
        std::fs::write(dir.path().join("new.rs"), "fn main() {}\n").unwrap();
        let diff = diff_against_base(dir.path(), "origin/main", None).unwrap();
        assert_eq!(diff.base_ref, "(no commits)");
        assert_eq!(diff.files.len(), 1);
    }

    #[test]
    fn health_marks_merged_clean_worktrees_safe_and_dirty_ones_not() {
        let dir = repo();
        let p = dir.path();
        let base = p.parent().unwrap().join(format!("{}-wt", p.file_name().unwrap().to_string_lossy()));
        let (merged, dirty) = (base.with_extension("merged"), base.with_extension("dirty"));
        add_worktree(p, &merged, "done", "main").unwrap();
        add_worktree(p, &dirty, "busy", "main").unwrap();
        std::fs::write(dirty.join("wip.txt"), "x").unwrap();

        let health = worktree_health(p, "main").unwrap();
        let find = |name: &str| health.iter().find(|h| h.branch.as_deref() == Some(name)).unwrap().clone();
        assert!(find("done").is_safe_to_remove());
        assert_eq!(find("busy").dirty_files, 1);
        assert!(!find("busy").is_safe_to_remove());

        remove_worktree(p, &merged, Some("done"), true).unwrap();
        assert!(!merged.exists());
        assert!(git(p, &["rev-parse", "--verify", "--quiet", "refs/heads/done"]).is_err());
        assert!(remove_worktree(p, &dirty, Some("busy"), true).is_err(), "dirty worktrees are kept");
        std::fs::remove_dir_all(&dirty).ok();
    }

    #[test]
    fn worktrees_branch_from_main_when_there_is_no_origin() {
        let dir = repo();
        let p = dir.path();
        let wt = p.parent().unwrap().join(format!("{}-no-origin", p.file_name().unwrap().to_string_lossy()));
        add_worktree(p, &wt, "feature/x", "origin/main").unwrap();
        assert_eq!(worktree_of(&wt).unwrap().branch.as_deref(), Some("feature/x"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn base_branches_and_option_like_names_are_refused() {
        let dir = repo();
        let p = dir.path();
        for bad in ["main", "master", "-D", "has space", "a..b", "release"] {
            let base_ref = if bad == "release" { "origin/release" } else { "origin/main" };
            assert!(check_branch_name(p, bad, base_ref).is_err(), "{bad} must be refused");
        }
        assert!(check_branch_name(p, "atomics/plan-ship", "origin/main").is_ok());
        let wt = p.parent().unwrap().join(format!("{}-bad", p.file_name().unwrap().to_string_lossy()));
        assert!(add_worktree(p, &wt, "-D", "main").is_err());
        assert!(!wt.exists());
    }

    #[test]
    fn worktree_path_template() {
        let path = worktree_path("{repo_parent}/{repo}-{slug}", Path::new("/r/shop"), "issue/42-fix it");
        assert_eq!(path, PathBuf::from("/r/shop-issue-42-fix-it"));
    }

    #[test]
    fn plan_task_paths_are_short_and_keep_templates_and_existing_locations() {
        use crate::plan::{Plan, Task};
        let repo = Path::new("/r/project");
        let plan = Plan { id: "ship-the-parser-and-improve-all-the-diagnostics".into(), ..Default::default() };
        let mut task = Task {
            id: "t-1".into(),
            title: "Improve parser diagnostics for incomplete input".into(),
            ..Default::default()
        };
        let branch = plan.task_branch(&task);
        assert_eq!(branch, "atomics/ship-the-parser-and-impr/t-1-improve-parser-diagnosti");
        let path =
            |template: &str, branch: &str, task: &Task| plan_task_worktree_path(template, repo, &plan, task, branch);
        assert_eq!(
            path("{repo_parent}/{repo}-{slug}", &branch, &task),
            Path::new("/r/project-ship-the-parser-and-impr-t-1")
        );
        assert_eq!(
            path("/trees/{slug}/{repo}", &format!("{branch}-2"), &task),
            Path::new("/trees/ship-the-parser-and-impr-t-1-2/project")
        );
        let old = "atomics/ship-the-parser-and-improve-all-the-diagnostics-t-1-improve-parser";
        assert_eq!(
            path("{repo_parent}/{repo}-{slug}", old, &task),
            worktree_path("{repo_parent}/{repo}-{slug}", repo, old)
        );
        task.branch = Some(branch.clone());
        task.worktree = Some(PathBuf::from("/existing/task-folder"));
        assert_eq!(path("/new/{slug}", &branch, &task), Path::new("/existing/task-folder"));
    }
}

//! Exact owned-user-unit control; failed observation never authorizes cleanup.
use super::job::Job;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Component, Path},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug)]
struct ManagerUnavailable;
impl std::fmt::Display for ManagerUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("artifact systemd control unavailable or uncertain")
    }
}
impl std::error::Error for ManagerUnavailable {}
pub(crate) fn manager_failure(e: &io::Error) -> bool {
    e.get_ref()
        .is_some_and(|inner| inner.is::<ManagerUnavailable>())
}
pub(super) fn error() -> io::Error {
    io::Error::other(ManagerUnavailable)
}
fn command(mut command: Command) -> io::Result<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| error())?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(error());
                }
                let mut bytes = Vec::new();
                child
                    .stdout
                    .take()
                    .ok_or_else(error)?
                    .take(16385)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > 16384 {
                    return Err(error());
                }
                return String::from_utf8(bytes).map_err(|_| error());
            }
            Ok(None) if started.elapsed() < Duration::from_secs(15) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                // The unreaped child handle owns this exact client process.
                let _ = child.kill();
                let _ = child.wait();
                return Err(error());
            }
        }
    }
}
fn ctl() -> Command {
    let mut c = Command::new("systemctl");
    c.args(["--user", "--no-ask-password", "--no-pager"]);
    c
}
pub(super) struct Status {
    fields: BTreeMap<String, String>,
}
impl Status {
    fn get(&self, key: &str) -> io::Result<&str> {
        self.fields.get(key).map(String::as_str).ok_or_else(error)
    }
    pub fn missing(&self) -> io::Result<bool> {
        Ok(self.get("LoadState")? == "not-found")
    }
    pub fn outcome(&self) -> io::Result<Option<(String, i32)>> {
        if self.missing()? {
            return Err(error());
        }
        if self.get("ActiveState")? == "failed" || self.get("SubState")? == "exited" {
            return Ok(Some((
                self.get("Result")?.to_owned(),
                self.get("ExecMainStatus")?.parse().map_err(|_| error())?,
            )));
        }
        Ok(None)
    }
}
pub(super) fn query(job: &Job) -> io::Result<Status> {
    let mut c = ctl();
    c.args(["show", "--property=LoadState,Transient,Description,ActiveState,SubState,Result,ExecMainCode,ExecMainStatus,ControlGroup", "--", &job.unit()]);
    let text = command(c)?;
    let fields = text
        .lines()
        .map(|line| {
            let (key, value) = line.split_once('=').ok_or_else(error)?;
            Ok((key.to_owned(), value.to_owned()))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let status = Status { fields };
    if !status.missing()?
        && (status.get("Transient")? != "yes" || status.get("Description")? != job.description())
    {
        return Err(io::Error::other("artifact unit ownership mismatch"));
    }
    Ok(status)
}
pub(super) fn launch(
    job: &Job,
    program: &Path,
    args: &[std::ffi::OsString],
    timeout: Duration,
) -> io::Result<()> {
    if !query(job)?.missing()? {
        return Err(io::Error::other("artifact unit already exists"));
    }
    let mut c = Command::new("systemd-run");
    c.args([
        "--user",
        "--quiet",
        "--no-ask-password",
        "--expand-environment=no",
        "--service-type=exec",
        "--remain-after-exit",
    ])
    .arg(format!("--unit={}", job.unit()))
    .arg(format!("--description={}", job.description()))
    .arg(format!(
        "--property=ConditionPathExists={}",
        job.stage().join("permit").display()
    ))
    .arg(format!(
        "--property=RuntimeMaxSec={}ms",
        timeout.as_millis().max(1)
    ))
    .args([
        "--property=Restart=no",
        "--property=ExitType=cgroup",
        "--property=KillMode=control-group",
        "--property=KillSignal=SIGKILL",
        "--property=SendSIGKILL=yes",
        "--property=TimeoutStartSec=15",
        "--property=TimeoutStopSec=5",
        "--property=StandardOutput=null",
        "--property=StandardError=null",
        "--property=StandardInput=null",
        "--property=UMask=0077",
        "--nice=19",
        "--",
    ])
    .arg(program)
    .args(args);
    command(c).map(|_| ())
}
fn empty_group(job: &Job, group: &str) -> io::Result<()> {
    if group.is_empty() {
        return Ok(());
    }
    let path = Path::new(group);
    if !path.is_absolute()
        || path.file_name().and_then(|s| s.to_str()) != Some(job.unit().as_str())
        || path
            .components()
            .any(|p| !matches!(p, Component::RootDir | Component::Normal(_)))
    {
        return Err(io::Error::other("artifact cgroup identity mismatch"));
    }
    let events = Path::new("/sys/fs/cgroup")
        .join(path.strip_prefix("/").map_err(|_| error())?)
        .join("cgroup.events");
    match fs::read_to_string(&events) {
        Ok(text) if text.lines().any(|line| line == "populated 0") => Ok(()),
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && !events.parent().ok_or_else(error)?.try_exists()? =>
        {
            Ok(())
        }
        _ => Err(io::Error::other("artifact cgroup is not proven empty")),
    }
}
pub(super) fn quiesce(job: &Job) -> io::Result<()> {
    let before = query(job)?;
    if before.missing()? {
        return Ok(());
    }
    let group = before.get("ControlGroup")?.to_owned();
    let mut c = ctl();
    c.args(["stop", "--", &job.unit()]);
    command(c)?;
    let after = query(job)?;
    if !after.missing()? {
        if !matches!(after.get("ActiveState")?, "inactive" | "failed") {
            return Err(error());
        }
        empty_group(job, after.get("ControlGroup")?)?;
    }
    empty_group(job, &group)?;
    if !after.missing()? && after.get("ActiveState")? == "failed" {
        let mut c = ctl();
        c.args(["reset-failed", "--", &job.unit()]);
        command(c)?;
    }
    Ok(())
}

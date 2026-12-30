use crate::{
    aur::Aur,
    auth::{self, Auth},
    inventory::Host,
    known_hosts::{self, inventory_known_hosts},
    results::ResultKind,
    ui::{Color, confirm, confirm_default_yes, interactive, stdout_color},
};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    os::fd::AsRawFd,
    path::Path,
    process::{Command, ExitStatus, Output, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CONNECT_TIMEOUT: &str = "6";
const CONNECTION_ATTEMPTS: usize = 3;
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const PROBE_OUTPUT_LIMIT: usize = 16 * 1024;
const MAX_CLOCK_SKEW: u64 = 120;
const CLOCK_SYNC_TIMEOUT: Duration = Duration::from_secs(60);
const CLOCK_SYNC_INTERVAL: Duration = Duration::from_secs(5);
const TIME_SERVICE_UNITS: &str = "systemd-timesyncd.service chronyd.service chrony.service \
                                 ntpd.service ntpsec.service openntpd.service";
pub(crate) struct ConnectError {
    pub(crate) kind: ResultKind,
    pub(crate) message: String,
    pub(crate) authentication_failed: bool,
}

pub(crate) struct Credentials {
    pub(crate) shared: Arc<Auth>,
    pub(crate) alternate: HashMap<String, Arc<Auth>>,
    pub(crate) sudo_alternate: HashMap<String, Arc<Auth>>,
}

impl Credentials {
    pub(crate) fn prompt(inventory: &Path) -> Result<Self, String> {
        let known_hosts = inventory_known_hosts(inventory)?;
        if let Some(path) = &known_hosts {
            println!("SSH known hosts: {}", path.display());
        }
        Ok(Self {
            shared: Arc::new(Auth::prompt()?.with_host_key_files(
                known_hosts,
                Some(inventory.with_extension("verified-host-keys")),
            )),
            alternate: HashMap::new(),
            sudo_alternate: HashMap::new(),
        })
    }

    pub(crate) fn for_host(&self, host: &Host) -> Arc<Auth> {
        self.alternate
            .get(&host.target())
            .cloned()
            .unwrap_or_else(|| Arc::clone(&self.shared))
    }

    pub(crate) fn for_sudo(&self, host: &Host, ssh_auth: &Arc<Auth>) -> Arc<Auth> {
        self.sudo_alternate
            .get(&host.target())
            .cloned()
            .unwrap_or_else(|| Arc::clone(ssh_auth))
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub(crate) fn ssh(host: &Host, remote: &str, interactive: bool, auth: &Auth) -> Command {
    ssh_at(host, remote, interactive, auth, &host.dial_address())
}

pub(crate) fn batch_ssh(host: &Host, remote: &str, terminal: bool, auth: &Auth) -> Command {
    batch_ssh_at(host, remote, terminal, auth, &host.dial_address())
}

fn batch_ssh_at(host: &Host, remote: &str, terminal: bool, auth: &Auth, address: &str) -> Command {
    ssh_with_policy(host, remote, terminal, auth, address, SshPolicy::Batch)
}

fn ssh_at(host: &Host, remote: &str, interactive: bool, auth: &Auth, address: &str) -> Command {
    ssh_with_policy(
        host,
        remote,
        interactive,
        auth,
        address,
        SshPolicy::Configured,
    )
}

enum SshPolicy {
    Configured,
    Strict,
    Batch,
}

fn ssh_with_policy(
    host: &Host,
    remote: &str,
    interactive: bool,
    auth: &Auth,
    address: &str,
    policy: SshPolicy,
) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-o",
        &format!("ConnectTimeout={CONNECT_TIMEOUT}"),
        "-o",
        "ConnectionAttempts=1",
        "-o",
        "NumberOfPasswordPrompts=1",
    ]);
    if !matches!(policy, SshPolicy::Configured) || auth.known_hosts().is_some() {
        cmd.args(["-o", "StrictHostKeyChecking=yes", "-o", "ControlPath=none"]);
    }
    if matches!(policy, SshPolicy::Batch) {
        cmd.args([
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "UpdateHostKeys=no",
        ]);
    }
    if let Some(path) = auth.known_hosts() {
        // OpenSSH expands the variable as a single path after parsing the option.
        cmd.env("FLEETTY_KNOWN_HOSTS", path).args([
            "-o",
            "UserKnownHostsFile=${FLEETTY_KNOWN_HOSTS}",
            "-o",
            "UpdateHostKeys=no",
        ]);
    }
    if interactive {
        cmd.arg("-tt");
    } else {
        cmd.arg("-T").stdin(Stdio::null());
    }
    cmd.arg("-l")
        .arg(&host.user)
        .arg("--")
        .arg(address)
        .arg(remote);
    auth.configure(&mut cmd);
    cmd
}

pub(crate) fn sized_interactive_command(remote: &str) -> String {
    with_terminal_size(remote, auth::terminal_size())
}

fn with_terminal_size(remote: &str, size: Option<(u16, u16)>) -> String {
    match size {
        Some((rows, cols)) if rows > 0 && cols > 0 => {
            // These numbers come from TIOCGWINSZ, never from host output or
            // user input. Failure to resize must not prevent maintenance.
            format!("stty rows {rows} cols {cols} >/dev/null 2>&1 || :; {remote}")
        }
        _ => remote.to_owned(),
    }
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_bounded(
    pipe: &mut impl Read,
    buffer: &mut Vec<u8>,
    limit: usize,
    keep_tail: bool,
) -> io::Result<bool> {
    let mut chunk = [0u8; 2048];
    match pipe.read(&mut chunk) {
        Ok(0) => Ok(false),
        Ok(n) if !keep_tail && n > limit.saturating_sub(buffer.len()) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "remote output exceeded the probe limit",
        )),
        Ok(n) => {
            if keep_tail {
                let overflow = (buffer.len() + n).saturating_sub(limit);
                buffer.drain(..overflow.min(buffer.len()));
            }
            let nbytes = n.min(limit);
            buffer.extend_from_slice(&chunk[n - nbytes..n]);
            Ok(true)
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) =>
        {
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

// Read short, noninteractive SSH commands without trusting the remote process
// to finish or produce a finite amount of output. Interactive updates and
// user-entered commands deliberately do not use this watchdog.
pub(crate) fn bounded_output(mut command: Command, input: Option<&[u8]>) -> io::Result<Output> {
    bounded_output_with(&mut command, input, PROBE_TIMEOUT, PROBE_OUTPUT_LIMIT)
}

fn bounded_output_with(
    command: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
    limit: usize,
) -> io::Result<Output> {
    collect_output(command, input, Some(timeout), limit, false)
}

pub(crate) fn package_output(mut command: Command, input: Option<&[u8]>) -> io::Result<Output> {
    // Long-running package operations retain only the diagnostic tail.
    collect_output(&mut command, input, None, PROBE_OUTPUT_LIMIT, true)
}

fn collect_output(
    command: &mut Command,
    input: Option<&[u8]>,
    timeout: Option<Duration>,
    limit: usize,
    keep_tail: bool,
) -> io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn()?;
    let start = Instant::now();
    let result = (|| -> io::Result<Output> {
        let mut stdin = child.stdin.take();
        if let Some(ref pipe) = stdin {
            set_nonblocking(pipe.as_raw_fd())?;
        }
        let mut sent = 0;
        let mut stdout = child.stdout.take().expect("piped SSH stdout");
        let mut stderr = child.stderr.take().expect("piped SSH stderr");
        set_nonblocking(stdout.as_raw_fd())?;
        set_nonblocking(stderr.as_raw_fd())?;
        let mut out = Vec::new();
        let mut err = Vec::new();
        let (mut out_open, mut err_open) = (true, true);
        loop {
            if timeout.is_some_and(|timeout| start.elapsed() >= timeout) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "remote SSH command timed out",
                ));
            }
            if let (Some(password), Some(pipe)) = (input, stdin.as_mut()) {
                let part = if sent < password.len() {
                    &password[sent..]
                } else {
                    b"\n".as_slice()
                };
                match pipe.write(part) {
                    Ok(n) => sent += n,
                    // A remote failure may close stdin before reading it. Keep
                    // the process diagnostic rather than reporting BrokenPipe.
                    Err(err) if err.kind() == io::ErrorKind::BrokenPipe => stdin = None,
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) => {}
                    Err(err) => return Err(err),
                }
                if sent > password.len() {
                    stdin = None;
                }
            }
            if out_open {
                out_open = read_bounded(&mut stdout, &mut out, limit, keep_tail)?;
            }
            if err_open {
                err_open = read_bounded(&mut stderr, &mut err, limit, keep_tail)?;
            }
            if let Some(status) = child.try_wait()?
                && !out_open
                && !err_open
            {
                return Ok(Output {
                    status,
                    stdout: out,
                    stderr: err,
                });
            }
            let mut fds = [
                libc::pollfd {
                    fd: stdout.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stderr.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            if !out_open {
                fds[0].fd = -1;
            }
            if !err_open {
                fds[1].fd = -1;
            }
            let interval = Duration::from_millis(50);
            let wait = timeout
                .map_or(interval, |limit| {
                    interval.min(limit.saturating_sub(start.elapsed()))
                })
                .as_millis() as i32;
            let polled = unsafe { libc::poll(fds.as_mut_ptr(), 2, wait) };
            if polled < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error());
            }
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub(crate) fn shutdown(host: &Host, auth: &Auth, sudo_auth: &Auth) -> io::Result<ExitStatus> {
    bounded_output(
        ssh(host, "sudo -S -p '' shutdown -h now", false, auth),
        Some(sudo_auth.password()),
    )
    .map(|output| output.status)
}

pub(crate) fn reboot(host: &Host, auth: &Auth, sudo_auth: &Auth) -> io::Result<ExitStatus> {
    bounded_output(
        ssh(host, "sudo -S -p '' reboot", false, auth),
        Some(sudo_auth.password()),
    )
    .map(|output| output.status)
}

fn classify_connection(code: Option<i32>, stderr: &str) -> (ResultKind, bool) {
    if code != Some(255) {
        // SSH reached the remote shell; its command failed. Retrying won't help.
        return (ResultKind::Failed, false);
    }
    if [
        "Connection refused",
        "Connection timed out",
        "Operation timed out",
        "No route to host",
        "Network is unreachable",
    ]
    .iter()
    .any(|message| stderr.contains(message))
        && !stderr.contains("Permission denied")
        && !stderr.contains("Host key verification failed")
        && !stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
    {
        (ResultKind::Unreachable, true)
    } else {
        // Unknown SSH errors are not proof of a down NIC. Do not silently
        // switch IPs on an authentication or host-key failure.
        (ResultKind::Failed, false)
    }
}

fn authentication_failed(code: Option<i32>, stderr: &str) -> bool {
    code == Some(255)
        && stderr.contains("Permission denied")
        && !stderr.contains("Permission denied (publickey).")
}

fn host_key_guidance(
    code: Option<i32>,
    stderr: &str,
    user: &str,
    address: &str,
    known_hosts: Option<&Path>,
) -> String {
    if code != Some(255) {
        return String::new();
    }
    if let Some(path) = known_hosts {
        return if stderr.contains("Host key verification failed")
            || stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        {
            format!(
                "\nVerify the host key for {address} through its console or administrator, then add or replace its verified entry in {} before rerunning Fleetty.",
                path.display()
            )
        } else {
            String::new()
        };
    }
    if stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED") {
        format!(
            "\nVerify the replacement key for {address} through its console or administrator. \
             For supported entries, approve the replacement when Fleetty asks or provide the verified public key in the inventory's .verified-host-keys file. \
             For other entries, follow the OpenSSH diagnostic and verify the replacement with `ssh -l {user} {address}`."
        )
    } else if stderr.contains(auth::HOST_KEY_CONFIRMATION_REQUIRED) {
        format!(
            "\nVerify this host's fingerprint using its console or administrator. \
             Approve the key when Fleetty asks, or add the verified public key to the inventory's known_hosts file. \
             You can also verify and save the key with `ssh -l {user} {address}`."
        )
    } else {
        String::new()
    }
}

fn connect(host: &Host, auth: &Auth) -> Result<String, ConnectError> {
    let addresses = host.connection_order();
    connect_with(host, |address| {
        let attempts = if address == *addresses.last().expect("at least one address") {
            CONNECTION_ATTEMPTS
        } else {
            1
        };
        connect_at(host, auth, address, attempts, || {
            probe_hostname(host, auth, address)
        })
    })
}

pub(crate) fn connect_batch(host: &Host, auth: &Auth) -> Result<String, ConnectError> {
    connect_with(host, |address| {
        connect_at(host, auth, address, 1, || {
            bounded_output(
                batch_ssh_at(host, "cat /proc/sys/kernel/hostname", false, auth, address),
                None,
            )
        })
    })
}

fn connect_with(
    host: &Host,
    mut try_address: impl FnMut(&str) -> Result<String, ConnectError>,
) -> Result<String, ConnectError> {
    let mut last_error = None;
    for address in host.connection_order() {
        match try_address(address) {
            Ok(name) => {
                host.set_dial_address(address);
                if address != host.address {
                    println!("{}: reachable via fallback {address}", host.target());
                }
                return Ok(name);
            }
            Err(err) if matches!(err.kind, ResultKind::Unreachable) => last_error = Some(err),
            Err(err) => return Err(err),
        }
    }
    Err(last_error.expect("at least one address"))
}

fn probe_hostname(host: &Host, auth: &Auth, address: &str) -> io::Result<Output> {
    // `hostname` is an optional package on some Arch installations.
    let ssh_probe = |strict| {
        ssh_with_policy(
            host,
            "cat /proc/sys/kernel/hostname",
            false,
            auth,
            address,
            if strict {
                SshPolicy::Strict
            } else {
                SshPolicy::Configured
            },
        )
    };
    let output = bounded_output(ssh_probe(false), None)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(255)
        && stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
    {
        match known_hosts::repair(
            address,
            &stderr,
            auth.known_hosts(),
            auth.verified_host_keys(),
        ) {
            Ok(true) => return bounded_output(ssh_probe(true), None),
            Ok(false) => {}
            Err(err) => eprintln!("{address}: could not repair the saved SSH host key: {err}"),
        }
        return Ok(output);
    }
    if output.status.code() != Some(255)
        || auth.known_hosts().is_some()
        || !interactive()
        || !stderr.contains(auth::HOST_KEY_CONFIRMATION_REQUIRED)
    {
        return Ok(output);
    }
    let Some(fingerprint) = auth::host_key_fingerprint(&stderr) else {
        return Ok(output);
    };
    println!("{address}: OpenSSH presented {fingerprint}");
    if !known_hosts::confirm_host_key("Trust this key and add it to known_hosts?")
        .map_err(io::Error::other)?
    {
        return Ok(output);
    }
    let mut command = ssh_probe(false);
    command.env(auth::VERIFIED_HOST_FINGERPRINT, fingerprint);
    bounded_output(command, None)
}

fn connect_at(
    host: &Host,
    auth: &Auth,
    address: &str,
    attempts: usize,
    mut probe: impl FnMut() -> io::Result<Output>,
) -> Result<String, ConnectError> {
    for attempt in 1..=attempts {
        let output = match probe() {
            Ok(output) => output,
            Err(err) if err.kind() == io::ErrorKind::TimedOut && attempt < attempts => {
                continue;
            }
            Err(err) => {
                return Err(ConnectError {
                    kind: if err.kind() == io::ErrorKind::TimedOut {
                        ResultKind::Unreachable
                    } else {
                        ResultKind::Failed
                    },
                    message: format!("{address}: SSH check failed: {err}"),
                    authentication_failed: false,
                });
            }
        };
        if output.status.success() {
            let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if name.is_empty() || name.contains(|c: char| c.is_control() || c.is_whitespace()) {
                return Err(ConnectError {
                    kind: ResultKind::Failed,
                    message: "invalid or empty remote hostname".into(),
                    authentication_failed: false,
                });
            }
            return Ok(name);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let (kind, retry) = classify_connection(output.status.code(), &stderr);
        if !retry || attempt == attempts {
            return Err(ConnectError {
                kind,
                message: format!(
                    "{address}: SSH check failed (exit {}, attempt {attempt}): {}{}{}",
                    output.status,
                    stderr.trim(),
                    if stderr.contains("Permission denied (publickey).") {
                        "\nServer requires an SSH key; if it is encrypted, unlock it with ssh-add before starting Fleetty. An account password cannot replace the key."
                    } else {
                        ""
                    },
                    host_key_guidance(
                        output.status.code(),
                        &stderr,
                        &host.user,
                        address,
                        auth.known_hosts()
                    )
                ),
                authentication_failed: authentication_failed(output.status.code(), &stderr),
            });
        }
        println!(
            "{}",
            stdout_color(
                &format!("SSH unavailable; retrying ({attempt}/{attempts})..."),
                Color::Yellow
            )
        );
        thread::sleep(Duration::from_secs(attempt as u64 * 2));
    }
    unreachable!()
}

pub(crate) fn connect_account(
    host: &Host,
    credentials: &mut Credentials,
) -> Result<(String, Arc<Auth>), ConnectError> {
    let shared = Arc::clone(&credentials.shared);
    connect_account_with(host, credentials, connect, |host| {
        let prompt = format!(
            "SSH authentication failed for {}. Try a different password for this account",
            host.target()
        );
        if !confirm(&prompt)? {
            return Ok(None);
        }
        let label = format!(
            "SSH and sudo password for {} (this run only): ",
            host.target()
        );
        Ok(Some(shared.prompt_with(&label)?))
    })
}

fn connect_account_with(
    host: &Host,
    credentials: &mut Credentials,
    mut try_connect: impl FnMut(&Host, &Auth) -> Result<String, ConnectError>,
    mut prompt_alternate: impl FnMut(&Host) -> Result<Option<Auth>, String>,
) -> Result<(String, Arc<Auth>), ConnectError> {
    let auth = credentials.for_host(host);
    match try_connect(host, &auth) {
        Ok(name) => Ok((name, auth)),
        Err(err)
            if err.authentication_failed && !credentials.alternate.contains_key(&host.target()) =>
        {
            let alternate = prompt_alternate(host).map_err(|message| ConnectError {
                kind: ResultKind::Failed,
                message,
                authentication_failed: false,
            })?;
            let Some(alternate) = alternate else {
                return Err(err);
            };
            let alternate = Arc::new(alternate);
            let name = try_connect(host, &alternate)?;
            credentials
                .alternate
                .insert(host.target(), Arc::clone(&alternate));
            Ok((name, alternate))
        }
        Err(err) => Err(err),
    }
}

enum SudoCheck {
    Accepted,
    WrongPassword,
    Failed(String),
}

fn check_sudo(host: &Host, ssh_auth: &Auth, sudo_auth: &Auth) -> SudoCheck {
    // Invalidate any cached sudo timestamp so a key-based SSH login cannot mask
    // an incorrect sudo password. The first check also supports NOPASSWD.
    let passwordless = bounded_output(ssh(host, "LC_ALL=C sudo -k -n -v", false, ssh_auth), None);
    match passwordless {
        Ok(output) if output.status.success() => return SudoCheck::Accepted,
        Ok(output) if output.status.code() == Some(255) => {
            return SudoCheck::Failed("SSH failed during sudo check".into());
        }
        Err(err) => return SudoCheck::Failed(format!("could not start sudo check: {err}")),
        _ => {}
    }
    match bounded_output(
        ssh(host, "LC_ALL=C sudo -k -S -p '' -v", false, ssh_auth),
        Some(sudo_auth.password()),
    ) {
        Ok(output) if output.status.success() => SudoCheck::Accepted,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if output.status.code() != Some(255) && sudo_password_rejected(&stderr) {
                SudoCheck::WrongPassword
            } else {
                SudoCheck::Failed(format!(
                    "sudo check failed ({}): {}",
                    output.status,
                    stderr.trim()
                ))
            }
        }
        Err(err) => SudoCheck::Failed(format!("sudo check: {err}")),
    }
}

fn sudo_password_rejected(stderr: &str) -> bool {
    stderr.contains("Sorry, try again.") || stderr.contains("incorrect password attempt")
}

pub(crate) fn prepare_sudo(
    host: &Host,
    ssh_auth: &Arc<Auth>,
    credentials: &mut Credentials,
) -> Result<Arc<Auth>, String> {
    prepare_sudo_with(host, ssh_auth, credentials, check_sudo, |host| {
        let prompt = format!(
            "{} rejected the sudo password. Try a different sudo password for this account",
            host.target()
        );
        if !confirm(&prompt)? {
            return Ok(None);
        }
        Ok(Some(ssh_auth.prompt_with(&format!(
            "Sudo password for {} (this run only): ",
            host.target()
        ))?))
    })
}

fn prepare_sudo_with(
    host: &Host,
    ssh_auth: &Arc<Auth>,
    credentials: &mut Credentials,
    mut verify: impl FnMut(&Host, &Auth, &Auth) -> SudoCheck,
    mut prompt: impl FnMut(&Host) -> Result<Option<Auth>, String>,
) -> Result<Arc<Auth>, String> {
    let sudo_auth = credentials.for_sudo(host, ssh_auth);
    match verify(host, ssh_auth, &sudo_auth) {
        SudoCheck::Accepted => Ok(sudo_auth),
        SudoCheck::Failed(err) => Err(err),
        SudoCheck::WrongPassword if !credentials.sudo_alternate.contains_key(&host.target()) => {
            let alternate = prompt(host)?.ok_or("sudo password rejected; host skipped")?;
            let alternate = Arc::new(alternate);
            match verify(host, ssh_auth, &alternate) {
                SudoCheck::Accepted => {
                    credentials
                        .sudo_alternate
                        .insert(host.target(), Arc::clone(&alternate));
                    Ok(alternate)
                }
                SudoCheck::WrongPassword => {
                    Err("alternate sudo password rejected; host skipped".into())
                }
                SudoCheck::Failed(err) => Err(err),
            }
        }
        SudoCheck::WrongPassword => Err("sudo password rejected; host skipped".into()),
    }
}

pub(crate) fn boot_id(host: &Host, auth: &Auth) -> Result<String, String> {
    boot_id_with(host, auth.known_hosts(), |address| {
        bounded_output(
            ssh_at(
                host,
                "cat /proc/sys/kernel/random/boot_id",
                false,
                auth,
                address,
            ),
            None,
        )
    })
}

pub(crate) fn batch_boot_id(host: &Host, auth: &Auth) -> Result<String, String> {
    boot_id_with(host, auth.known_hosts(), |address| {
        bounded_output(
            batch_ssh_at(
                host,
                "cat /proc/sys/kernel/random/boot_id",
                false,
                auth,
                address,
            ),
            None,
        )
    })
}

fn boot_id_with(
    host: &Host,
    known_hosts: Option<&Path>,
    mut read: impl FnMut(&str) -> io::Result<Output>,
) -> Result<String, String> {
    for address in host.connection_order() {
        let output = match read(address) {
            Ok(output) => output,
            Err(err) if err.kind() == io::ErrorKind::TimedOut => continue,
            Err(err) => return Err(err.to_string()),
        };
        if output.status.success() {
            let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if id.is_empty() {
                return Err("could not read boot ID".into());
            }
            if address != host.dial_address() {
                println!("{}: SSH now reachable via {address}", host.target());
            }
            host.set_dial_address(address);
            return Ok(id);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !matches!(
            classify_connection(output.status.code(), &stderr).0,
            ResultKind::Unreachable
        ) {
            return Err(format!(
                "{address}: could not read boot ID: {}{}",
                stderr.trim(),
                host_key_guidance(
                    output.status.code(),
                    &stderr,
                    &host.user,
                    address,
                    known_hosts
                )
            ));
        }
    }
    Err("could not read boot ID: all addresses unreachable".into())
}

const DETECT_AUR: &str = "if command -v paru >/dev/null 2>&1; then echo paru; \
                          elif command -v yay >/dev/null 2>&1; then echo yay; else echo none; fi";

pub(crate) fn detect_aur(host: &Host, auth: &Auth) -> Result<Aur, String> {
    aur_from(ssh(host, DETECT_AUR, false, auth), host)
}

pub(crate) fn batch_aur(host: &Host, auth: &Auth) -> Result<Aur, String> {
    aur_from(batch_ssh(host, DETECT_AUR, false, auth), host)
}

fn aur_from(command: Command, host: &Host) -> Result<Aur, String> {
    let output = bounded_output(command, None).map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(format!("{}: could not detect AUR helper", host.target()));
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "paru" => Ok(Aur::Paru),
        "yay" => Ok(Aur::Yay),
        "none" => Ok(Aur::None),
        _ => Err(format!("{}: unexpected AUR helper response", host.target())),
    }
}

pub(crate) enum PreflightError {
    Check(String),
    Clock(String),
}

impl std::fmt::Display for PreflightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Check(message) | Self::Clock(message) => f.write_str(message),
        }
    }
}

pub(crate) fn preflight(
    host: &Host,
    auth: &Auth,
    enable_ntp: impl FnOnce() -> Result<(), String>,
) -> Result<(), PreflightError> {
    let lock = || ssh(host, CHECK_LOCK, false, auth);
    check_pacman_lock(lock()).map_err(PreflightError::Check)?;
    let Some(skew) = clock_skew(host, auth, PROBE_TIMEOUT).map_err(PreflightError::Check)? else {
        return Ok(());
    };
    let message = format!(
        "clock differs from this computer by at least {skew}s (maximum allowed {MAX_CLOCK_SKEW}s)"
    );
    if !interactive() {
        return Err(PreflightError::Clock(format!(
            "{message}; time recovery requires an interactive terminal"
        )));
    }
    println!("{}: {message}", host.target());
    repair_clock(host, auth, enable_ntp)
        .map_err(|err| PreflightError::Clock(format!("{message}; {err}")))?;
    check_pacman_lock(lock()).map_err(PreflightError::Check)
}

const CHECK_LOCK: &str = "test ! -e /var/lib/pacman/db.lck";

pub(crate) fn batch_preflight(host: &Host, auth: &Auth) -> Result<(), String> {
    check_pacman_lock(batch_ssh(host, CHECK_LOCK, false, auth))?;
    if let Some(skew) = measure_clock(batch_ssh(host, "date +%s", false, auth), PROBE_TIMEOUT)? {
        return Err(format!(
            "clock differs by at least {skew}s (maximum allowed {MAX_CLOCK_SKEW}s); requires interactive review"
        ));
    }
    Ok(())
}

fn check_pacman_lock(command: Command) -> Result<(), String> {
    let lock = bounded_output(command, None).map_err(|e| format!("pacman lock check: {e}"))?;
    if !lock.status.success() {
        return Err("pacman database is locked or the lock check failed".into());
    }
    Ok(())
}

fn clock_skew(host: &Host, auth: &Auth, timeout: Duration) -> Result<Option<u64>, String> {
    measure_clock(ssh(host, "date +%s", false, auth), timeout)
}

fn measure_clock(mut command: Command, timeout: Duration) -> Result<Option<u64>, String> {
    // `timedatectl` can report "no" for hosts using a different time service.
    // Compare the actual remote clock against this computer instead, accounting
    // for the time spent establishing the SSH connection.
    let before = unix_time()?;
    let clock = bounded_output_with(&mut command, None, timeout, PROBE_OUTPUT_LIMIT)
        .map_err(|e| format!("remote clock check: {e}"))?;
    let after = unix_time()?;
    if !clock.status.success() {
        return Err(format!(
            "remote clock check failed: {}",
            String::from_utf8_lossy(&clock.stderr).trim()
        ));
    }
    let remote = String::from_utf8_lossy(&clock.stdout)
        .trim()
        .parse::<u64>()
        .map_err(|_| "remote clock returned an invalid Unix timestamp".to_string())?;
    Ok((!clock_within_range(before, after, remote))
        .then(|| before.abs_diff(remote).min(after.abs_diff(remote))))
}

#[derive(Debug, PartialEq, Eq)]
enum TimeSync {
    Running,
    Disabled,
    Unavailable,
}

fn time_property<'a>(output: &'a str, name: &str) -> Option<&'a str> {
    output
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

fn time_sync_status(output: &str) -> Result<TimeSync, String> {
    if time_property(output, "ExistingTimeService") == Some("yes") {
        return Ok(TimeSync::Running);
    }
    match (
        time_property(output, "NTP"),
        time_property(output, "CanNTP"),
    ) {
        (Some("yes"), _) => Ok(TimeSync::Running),
        (Some("no"), Some("yes")) => Ok(TimeSync::Disabled),
        (Some("no"), Some("no")) => Ok(TimeSync::Unavailable),
        _ => Err("could not determine NTP status".into()),
    }
}

fn remote_time_sync(host: &Host, auth: &Auth) -> Result<TimeSync, String> {
    // An active service may not be registered with systemd-timedated.
    let command = format!(
        "systemctl is-active --quiet {TIME_SERVICE_UNITS}; \
         case $? in \
                     0) printf 'ExistingTimeService=yes\\n';; \
                     3|4) timedatectl show -p NTP -p CanNTP;; \
                     *) exit 1;; \
         esac"
    );
    let output = bounded_output(ssh(host, &command, false, auth), None)
        .map_err(|err| format!("could not check remote time service: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not check remote time service ({})",
            output.status
        ));
    }
    time_sync_status(&String::from_utf8_lossy(&output.stdout))
        .map_err(|err| format!("remote: {err}"))
}

fn local_time_status(timeout: Duration) -> Result<String, String> {
    let mut command = Command::new("timedatectl");
    command
        .args(["show", "-p", "NTPSynchronized", "-p", "NTP", "-p", "CanNTP"])
        .stdin(Stdio::null());
    let output = bounded_output_with(&mut command, None, timeout, PROBE_OUTPUT_LIMIT)
        .map_err(|err| format!("could not check the local clock: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not check the local clock ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|err| format!("invalid local clock status: {err}"))
}

fn ensure_local_clock() -> Result<(), String> {
    let status = local_time_status(PROBE_TIMEOUT)?;
    match time_property(&status, "NTPSynchronized") {
        Some("yes") => return Ok(()),
        Some("no") => {}
        _ => return Err("could not verify whether the local clock is synchronized".into()),
    }
    let sync = time_sync_status(&status).map_err(|err| format!("local: {err}"))?;
    if sync != TimeSync::Running {
        // Don't start a second service if one was started outside timedatectl.
        let mut command = Command::new("systemctl");
        command
            .args(["is-active", "--quiet"])
            .args(TIME_SERVICE_UNITS.split_whitespace())
            .stdin(Stdio::null());
        let active = bounded_output(command, None)
            .map_err(|err| format!("could not check for an active local time service: {err}"))?;
        match active.status.code() {
            Some(0) => {}
            Some(3 | 4) if sync == TimeSync::Disabled => {
                println!("Local clock is unsynchronized. Proposed command on this computer:");
                println!("  sudo timedatectl set-ntp true");
                if !confirm_default_yes("Repair the local clock and recheck?")? {
                    return Err("local time synchronization repair declined".into());
                }
                // Local sudo authenticates through the terminal, independently of SSH.
                let result = Command::new("sudo")
                    .args(["--", "timedatectl", "set-ntp", "true"])
                    .status()
                    .map_err(|err| format!("could not enable local time synchronization: {err}"))?;
                if !result.success() {
                    return Err(format!(
                        "could not enable local time synchronization ({result})"
                    ));
                }
            }
            Some(3 | 4) => return Err("no supported local time service is available".into()),
            _ => return Err("could not check for an active local time service".into()),
        }
    }
    println!("Waiting up to 60s for this computer to synchronize");
    if !wait_for_clock(|timeout| {
        Ok(time_property(&local_time_status(timeout)?, "NTPSynchronized") == Some("yes"))
    })? {
        return Err("the local clock did not synchronize within 60s".into());
    }
    println!("Local clock synchronized");
    Ok(())
}

fn repair_clock(
    host: &Host,
    auth: &Auth,
    enable_ntp: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    ensure_local_clock()?;
    if clock_skew(host, auth, PROBE_TIMEOUT)?.is_none() {
        println!("{}: clock check passed", host.target());
        return Ok(());
    }
    match remote_time_sync(host, auth)? {
        TimeSync::Unavailable => return Err("no supported time service is available".into()),
        TimeSync::Running => println!("{}: time sync already enabled; rechecking", host.target()),
        TimeSync::Disabled => {
            println!(
                "{}: local clock synchronized; remote NTP disabled",
                host.target()
            );
            println!("Proposed command on {}:", host.target());
            println!("  sudo timedatectl set-ntp true");
            if !confirm_default_yes("Repair the remote clock and recheck?")? {
                return Err("time synchronization repair declined".into());
            }
            enable_ntp()?;
        }
    }
    println!("{}: waiting up to 60s for clocks to agree", host.target());
    if !wait_for_clock(|timeout| Ok(clock_skew(host, auth, timeout)?.is_none()))? {
        return Err(format!(
            "clock still outside the {MAX_CLOCK_SKEW}s tolerance after 60s"
        ));
    }
    println!("{}: clock check passed", host.target());
    Ok(())
}

fn wait_for_clock(mut ready: impl FnMut(Duration) -> Result<bool, String>) -> Result<bool, String> {
    let deadline = Instant::now() + CLOCK_SYNC_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        if ready(remaining.min(PROBE_TIMEOUT))? {
            return Ok(true);
        }
        thread::sleep(CLOCK_SYNC_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

pub(crate) fn enable_time_sync(host: &Host, auth: &Auth, sudo_auth: &Auth) -> Result<(), String> {
    let output = bounded_output(
        ssh(
            host,
            "sudo -S -p '' -- timedatectl set-ntp true",
            false,
            auth,
        ),
        Some(sudo_auth.password()),
    )
    .map_err(|err| format!("could not enable remote time synchronization: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not enable remote time synchronization ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn clock_within_range(before: u64, after: u64, remote: u64) -> bool {
    remote >= before.saturating_sub(MAX_CLOCK_SKEW)
        && remote <= after.saturating_add(MAX_CLOCK_SKEW)
}

fn unix_time() -> Result<u64, String> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("local clock check: {e}"))?
        .as_secs())
}

pub(crate) fn check_host(
    host: &Host,
    auth: &Arc<Auth>,
    credentials: &mut Credentials,
) -> Result<Aur, String> {
    preflight(host, auth, || {
        let sudo_auth = prepare_sudo(host, auth, credentials)?;
        enable_time_sync(host, auth, &sudo_auth)
    })
    .map_err(|err| err.to_string())?;
    boot_id(host, auth)?;
    detect_aur(host, auth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{Inventory, build_hosts};
    use crate::results::ResultKind;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::ExitStatusExt;
    use std::{collections::HashMap, fs, process::Command};

    fn multi_ip_host() -> Host {
        let inventory: Inventory = toml::from_str(
            "[pcs]\n\"192.0.2.1\" = { fallback_ips = [\"192.0.2.2\", \"192.0.2.3\"], users = \"admin\" }",
        ).unwrap();
        build_hosts(&inventory).unwrap().remove(0)
    }

    #[test]
    fn unreachable_primary_uses_fallback_but_auth_or_host_key_failure_does_not() {
        let host = multi_ip_host();
        let mut tried = Vec::new();
        assert_eq!(
            connect_with(&host, |ip| {
                tried.push(ip.to_owned());
                if ip == "192.0.2.1" {
                    Err(ConnectError {
                        kind: ResultKind::Unreachable,
                        message: "offline".into(),
                        authentication_failed: false,
                    })
                } else {
                    Ok("workstation".into())
                }
            })
            .map_err(|e| e.message)
            .unwrap(),
            "workstation"
        );
        assert_eq!(tried, ["192.0.2.1", "192.0.2.2"]);
        assert_eq!(host.target(), "admin@192.0.2.1");
        assert_eq!(host.dial_address(), "192.0.2.2");
        let auth = Auth::for_test(b"shared");
        let args: Vec<_> = ssh(&host, "true", false, &auth)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"192.0.2.2".to_string()));

        host.set_dial_address("192.0.2.1");
        for message in ["Permission denied", "Host key verification failed"] {
            let mut tried = Vec::new();
            let error = connect_with(&host, |ip| {
                tried.push(ip.to_owned());
                Err(ConnectError {
                    kind: ResultKind::Failed,
                    message: message.into(),
                    authentication_failed: message == "Permission denied",
                })
            })
            .err()
            .unwrap();
            assert_eq!(error.message, message);
            assert_eq!(tried, ["192.0.2.1"]);
        }
    }

    #[test]
    fn boot_id_falls_back_after_a_nic_goes_down_but_not_on_key_failure() {
        let host = multi_ip_host();
        let mut tried = Vec::new();
        let id = boot_id_with(&host, None, |ip| {
            tried.push(ip.to_owned());
            Ok(if ip == "192.0.2.1" {
                Output {
                    status: ExitStatus::from_raw(255 << 8),
                    stdout: vec![],
                    stderr: b"No route to host".to_vec(),
                }
            } else {
                Output {
                    status: ExitStatus::from_raw(0),
                    stdout: b"new-boot-id\n".to_vec(),
                    stderr: vec![],
                }
            })
        })
        .unwrap();
        assert_eq!(id, "new-boot-id");
        assert_eq!(tried, ["192.0.2.1", "192.0.2.2"]);
        assert_eq!(host.dial_address(), "192.0.2.2");

        host.set_dial_address("192.0.2.1");
        let mut tried = Vec::new();
        let error = boot_id_with(&host, None, |ip| {
            tried.push(ip.to_owned());
            Ok(Output {
                status: ExitStatus::from_raw(255 << 8),
                stdout: vec![],
                stderr: b"REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed"
                    .to_vec(),
            })
        })
        .unwrap_err();
        assert!(error.contains("Verify the replacement key for 192.0.2.1"));
        assert_eq!(tried, ["192.0.2.1"]);
    }

    #[test]
    fn ssh_uses_configured_host_key_policy() {
        let host = Host {
            address: "192.0.2.1".into(),
            fallback_ips: vec![],
            active_address: Default::default(),
            user: "admin".into(),
            groups: vec![],
            priority: false,
            personal: false,
            preselect: true,
        };
        let auth = Auth::for_test(b"test-secret");
        let args: Vec<_> = ssh(&host, "true", false, &auth)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|arg| arg.contains("KnownHostsFile=")));
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("StrictHostKeyChecking="))
        );

        assert!(!args.iter().any(|arg| arg.contains("UpdateHostKeys=")));
    }

    #[test]
    fn inventory_known_hosts_is_optional_and_used_with_strict_checking() {
        let dir = tempfile::tempdir().unwrap();
        let inventory = dir.path().join("office ${literal} %h.toml");
        let path = inventory.with_extension("known_hosts");
        assert!(inventory_known_hosts(&inventory).unwrap().is_none());

        fs::create_dir(&path).unwrap();
        assert!(inventory_known_hosts(&inventory).is_err());
        fs::remove_dir(&path).unwrap();
        fs::write(&path, "# example").unwrap();
        let known_hosts = path.canonicalize().unwrap();
        assert_eq!(
            inventory_known_hosts(&inventory).unwrap(),
            Some(known_hosts.clone())
        );

        let auth =
            Auth::for_test(b"test-secret").with_host_key_files(Some(known_hosts.clone()), None);
        let command = ssh(&multi_ip_host(), "true", false, &auth);
        let args: Vec<_> = command.get_args().collect();
        assert!(args.contains(&std::ffi::OsStr::new(
            "UserKnownHostsFile=${FLEETTY_KNOWN_HOSTS}"
        )));
        assert!(args.contains(&std::ffi::OsStr::new("StrictHostKeyChecking=yes")));
        assert!(args.contains(&std::ffi::OsStr::new("UpdateHostKeys=no")));
        assert!(args.contains(&std::ffi::OsStr::new("ControlPath=none")));
        assert!(command.get_envs().any(|(name, value)| {
            name == "FLEETTY_KNOWN_HOSTS" && value == Some(known_hosts.as_os_str())
        }));
    }

    #[test]
    fn interactive_terminal_size_is_set_before_remote_work() {
        let remote = with_terminal_size("printf ready", Some((42, 132)));
        assert_eq!(
            remote,
            "stty rows 42 cols 132 >/dev/null 2>&1 || :; printf ready"
        );
        // Even without a PTY (as in this test), a failed stty cannot block
        // the original remote command.
        let output = Command::new("sh").arg("-c").arg(&remote).output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"ready");
        assert!(output.stderr.is_empty());
        assert_eq!(with_terminal_size("printf ready", None), "printf ready");
        assert_eq!(
            with_terminal_size("printf ready", Some((0, 132))),
            "printf ready"
        );

        // An SSH -tt session supplies a PTY. Confirm stty actually changes its
        // geometry, not merely that the command string contains the numbers.
        let (mut master, mut slave) = (-1, -1);
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        let _master = unsafe { OwnedFd::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        let output = Command::new("sh")
            .arg("-c")
            .arg(with_terminal_size("stty size", Some((42, 132))))
            .stdin(Stdio::from(slave))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"42 132\n");
    }
    #[test]
    fn only_ssh_authentication_failure_offers_alternate_password() {
        assert!(authentication_failed(
            Some(255),
            "Permission denied (publickey,password)."
        ));
        for (status, message) in [
            (Some(255), "Connection refused"),
            (Some(255), "Host key verification failed"),
            (Some(255), "Permission denied (publickey)."),
            (Some(1), "Permission denied"),
        ] {
            assert!(!authentication_failed(status, message));
        }
    }

    #[test]
    fn changed_host_key_guidance_is_specific_and_never_removes_keys() {
        let host = Host {
            address: "192.0.2.1".into(),
            fallback_ips: vec![],
            active_address: Default::default(),
            user: "admin".into(),
            groups: vec![],
            priority: false,
            personal: false,
            preselect: true,
        };
        let warning = "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nSHA256:example\nHost key verification failed.";
        let guidance = host_key_guidance(Some(255), warning, &host.user, &host.address, None);
        assert!(guidance.contains("Verify the replacement key for 192.0.2.1"));
        assert!(guidance.contains("approve the replacement when Fleetty asks"));
        assert!(!guidance.contains("ssh-keygen"));
        assert!(guidance.contains("ssh -l admin 192.0.2.1"));
        let (kind, retry) = classify_connection(Some(255), warning);
        assert!(matches!(kind, ResultKind::Failed));
        assert!(!retry);
        for (code, message) in [
            (Some(255), "Host key verification failed."),
            (Some(255), "Connection refused"),
            (Some(1), warning),
        ] {
            assert!(host_key_guidance(code, message, &host.user, &host.address, None).is_empty());
        }
        let sidecar = Path::new("/fleet/office.known_hosts");
        let guidance = host_key_guidance(Some(255), warning, "admin", "192.0.2.1", Some(sidecar));
        assert!(guidance.contains("/fleet/office.known_hosts"));
        assert!(guidance.contains("192.0.2.1"));
        assert!(!guidance.contains("ssh-keygen"));
    }

    #[test]
    fn first_use_host_key_guidance_uses_the_actual_address_and_does_not_remove_keys() {
        let stderr = format!(
            "{}\nHost key verification failed.",
            auth::HOST_KEY_CONFIRMATION_REQUIRED
        );
        let guidance = host_key_guidance(Some(255), &stderr, "admin", "2001:db8::4", None);
        assert!(guidance.contains("ssh -l admin 2001:db8::4"));
        assert!(guidance.contains("Approve the key when Fleetty asks"));
        assert!(!guidance.contains("ssh-keygen"));
    }

    #[test]
    fn alternate_password_is_tried_once_and_remembered_per_account() {
        let mut credentials = Credentials {
            shared: Arc::new(Auth::for_test(b"shared")),
            alternate: HashMap::new(),
            sudo_alternate: HashMap::new(),
        };
        let admin = Host {
            address: "192.0.2.1".into(),
            fallback_ips: vec![],
            active_address: Default::default(),
            user: "admin".into(),
            groups: vec!["servers".into()],
            priority: false,
            personal: false,
            preselect: true,
        };
        let deploy = Host {
            user: "deploy".into(),
            ..admin.clone()
        };
        let mut attempted = Vec::new();
        let mut prompted = Vec::new();
        let mut connect = |host: &Host, auth: &Auth| {
            attempted.push((host.user.clone(), auth.password().to_vec()));
            if host.user == "deploy" && auth.password() == b"shared" {
                Err(ConnectError {
                    kind: ResultKind::Failed,
                    message: "Permission denied".into(),
                    authentication_failed: true,
                })
            } else {
                Ok("test-machine".into())
            }
        };
        let mut prompt = |host: &Host| {
            prompted.push(host.target());
            Ok(Some(Auth::for_test(b"alternate")))
        };
        connect_account_with(&admin, &mut credentials, &mut connect, &mut prompt)
            .map_err(|err| err.message)
            .unwrap();
        connect_account_with(&deploy, &mut credentials, &mut connect, &mut prompt)
            .map_err(|err| err.message)
            .unwrap();
        connect_account_with(&deploy, &mut credentials, &mut connect, &mut prompt)
            .map_err(|err| err.message)
            .unwrap();
        assert_eq!(prompted, ["deploy@192.0.2.1"]);
        assert_eq!(
            attempted,
            [
                ("admin".into(), b"shared".to_vec()),
                ("deploy".into(), b"shared".to_vec()),
                ("deploy".into(), b"alternate".to_vec()),
                ("deploy".into(), b"alternate".to_vec()),
            ]
        );
        assert_eq!(credentials.alternate.len(), 1);
    }

    #[test]
    fn key_login_can_use_a_separate_sudo_password_without_affecting_other_accounts() {
        let mut credentials = Credentials {
            shared: Arc::new(Auth::for_test(b"shared")),
            alternate: HashMap::new(),
            sudo_alternate: HashMap::new(),
        };
        let host = Host {
            address: "192.0.2.1".into(),
            fallback_ips: vec![],
            active_address: Default::default(),
            user: "deploy".into(),
            groups: vec!["servers".into()],
            priority: false,
            personal: false,
            preselect: true,
        };
        let other = Host {
            user: "admin".into(),
            ..host.clone()
        };
        let ssh_auth = Arc::clone(&credentials.shared); // SSH connected via key
        let mut tried = Vec::new();
        let mut prompts = 0;
        let mut verify = |_: &Host, ssh: &Auth, sudo: &Auth| {
            assert_eq!(ssh.password(), b"shared");
            tried.push(sudo.password().to_vec());
            if sudo.password() == b"sudo-only" {
                SudoCheck::Accepted
            } else {
                SudoCheck::WrongPassword
            }
        };
        let mut prompt = |_: &Host| {
            prompts += 1;
            Ok(Some(Auth::for_test(b"sudo-only")))
        };
        let chosen =
            prepare_sudo_with(&host, &ssh_auth, &mut credentials, &mut verify, &mut prompt)
                .unwrap();
        assert_eq!(chosen.password(), b"sudo-only");
        prepare_sudo_with(&host, &ssh_auth, &mut credentials, &mut verify, &mut prompt).unwrap();
        assert_eq!(
            tried,
            [
                b"shared".to_vec(),
                b"sudo-only".to_vec(),
                b"sudo-only".to_vec()
            ]
        );
        assert_eq!(prompts, 1);
        assert_eq!(
            credentials.for_sudo(&other, &ssh_auth).password(),
            b"shared"
        );
        assert_eq!(credentials.for_host(&host).password(), b"shared");
    }

    #[test]
    fn sudo_non_authentication_failure_does_not_prompt() {
        assert!(sudo_password_rejected("sudo: 1 incorrect password attempt"));
        assert!(!sudo_password_rejected(
            "sudo: user is not allowed to run sudo"
        ));
        let host = Host {
            address: "192.0.2.1".into(),
            fallback_ips: vec![],
            active_address: Default::default(),
            user: "admin".into(),
            groups: vec![],
            priority: false,
            personal: false,
            preselect: true,
        };
        let mut credentials = Credentials {
            shared: Arc::new(Auth::for_test(b"shared")),
            alternate: HashMap::new(),
            sudo_alternate: HashMap::new(),
        };
        let ssh_auth = Arc::clone(&credentials.shared);
        let result = prepare_sudo_with(
            &host,
            &ssh_auth,
            &mut credentials,
            |_, _, _| SudoCheck::Failed("not permitted".into()),
            |_| panic!("must not prompt for policy failures"),
        );
        assert!(result.is_err());
    }

    #[test]
    fn remote_failure_is_not_a_network_failure() {
        let (kind, retry) = classify_connection(Some(127), "bash: hostname: command not found");
        assert!(matches!(kind, ResultKind::Failed));
        assert!(!retry);
        let (kind, retry) = classify_connection(Some(255), "ssh: connect: No route to host");
        assert!(matches!(kind, ResultKind::Unreachable));
        assert!(retry);
        for stderr in [
            "Permission denied (publickey).",
            "Host key verification failed.",
            "No ED25519 host key is known and you have requested strict checking.",
            "Connection closed by UNKNOWN port 65535",
            "Permission denied; No route to host",
        ] {
            let (kind, retry) = classify_connection(Some(255), stderr);
            assert!(matches!(kind, ResultKind::Failed), "{stderr}");
            assert!(!retry, "{stderr}");
        }
    }

    #[test]
    fn noninteractive_commands_have_output_and_time_limits() {
        let mut normal = Command::new("sh");
        normal.args(["-c", "printf ok; printf warn >&2"]);
        let output = bounded_output_with(&mut normal, None, Duration::from_secs(1), 8).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"ok");
        assert_eq!(output.stderr, b"warn");

        let mut oversized = Command::new("sh");
        oversized.args(["-c", "printf 123456789"]);
        assert_eq!(
            bounded_output_with(&mut oversized, None, Duration::from_secs(1), 8)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );

        let mut stalled = Command::new("sh");
        stalled.args(["-c", "exec sleep 2"]);
        assert_eq!(
            bounded_output_with(&mut stalled, None, Duration::from_millis(80), 8)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );

        let mut password = Command::new("sh");
        password.args(["-c", "read -r input; [ \"$input\" = test-only ]"]);
        assert!(
            bounded_output_with(&mut password, Some(b"test-only"), Duration::from_secs(1), 8)
                .unwrap()
                .status
                .success()
        );

        let mut never_reads = Command::new("sh");
        never_reads.args(["-c", "exec sleep 2"]);
        assert_eq!(
            bounded_output_with(
                &mut never_reads,
                Some(&vec![b'x'; 128 * 1024]),
                Duration::from_millis(80),
                8,
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );

        let mut floods = Command::new("sh");
        floods.args(["-c", "while :; do printf 123456789; done"]);
        assert_eq!(
            bounded_output_with(&mut floods, None, Duration::from_secs(1), 8)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn package_output_drains_large_streams_and_keeps_the_diagnostic_tail() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "i=0; while [ \"$i\" -lt 2048 ]; do \
             printf '0123456789'; printf '9876543210' >&2; i=$((i+1)); done; \
             printf 'done'; printf 'error detail' >&2",
        ]);
        let output = package_output(command, None).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), PROBE_OUTPUT_LIMIT);
        assert_eq!(output.stderr.len(), PROBE_OUTPUT_LIMIT);
        assert!(output.stdout.ends_with(b"done"));
        assert!(output.stderr.ends_with(b"error detail"));
    }

    #[test]
    fn clock_check_compares_actual_time_not_sync_service() {
        assert!(clock_within_range(1_000, 1_002, 1_001));
        assert!(clock_within_range(1_000, 1_002, 880));
        assert!(!clock_within_range(1_000, 1_002, 879));
        assert!(!clock_within_range(1_000, 1_002, 1_123));
    }

    #[test]
    fn time_sync_status_preserves_running_services_and_requires_explicit_support() {
        for (output, status) in [
            ("CanNTP=yes\nNTP=yes\n", TimeSync::Running),
            ("NTP=no\nCanNTP=yes\n", TimeSync::Disabled),
            ("CanNTP=no\nNTP=no\n", TimeSync::Unavailable),
            (
                "CanNTP=no\nNTP=no\nExistingTimeService=yes\n",
                TimeSync::Running,
            ),
        ] {
            assert_eq!(time_sync_status(output).unwrap(), status);
        }
        assert!(time_sync_status("NTP=no\n").is_err());
        assert!(time_sync_status("").is_err());
    }
}

use crate::{
    aur::Aur,
    auth::Auth,
    inventory::Host,
    results::ResultKind,
    routines::wait_for_reboot,
    ssh::{
        Credentials, batch_aur, batch_boot_id, batch_preflight, batch_ssh, bounded_output,
        connect_batch, package_output, sized_interactive_command,
    },
    ui::{ask, confirm_default_yes, interactive, menu_marks, menu_title, pretty_menu},
};
use std::{
    collections::HashSet,
    io,
    process::{Command, ExitStatus},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

#[derive(Clone, Copy)]
pub(crate) struct Options {
    workers: usize,
    automatic_aur: bool,
}

impl Options {
    pub(crate) fn choose(
        hosts: &[&Host],
        reboots: &HashSet<String>,
    ) -> Result<Option<Self>, String> {
        let worker_limit = hosts.iter().filter(|host| !host.priority).count().max(1);
        let default = worker_limit.min(3);
        let workers = loop {
            let input = ask(&format!("Concurrent batch workers [{default}]: "))?;
            if input.is_empty() {
                break default;
            }
            if let Ok(workers) = input.parse::<usize>()
                && (1..=worker_limit).contains(&workers)
            {
                break workers;
            }
            println!("Enter a number between 1 and {worker_limit}.");
        };
        let automatic_aur = pretty_menu(
            "AUR updates (paru / yay)",
            &[
                "Review interactively — one machine at a time",
                "Skip reviews and install automatically",
            ],
            Some(2),
        )? == 2;
        if !automatic_aur && !interactive() {
            return Err("interactive AUR review requires a terminal".into());
        }

        menu_title("Batch update");
        let (line, prompt) = menu_marks();
        println!(
            "{line} {} machine(s), up to {workers} background worker(s).",
            hosts.len()
        );
        println!("{line} Priority machines run first, one at a time.");
        println!("{line} Official packages: full pacman upgrade using default answers.");
        println!(
            "{line} AUR: {}. Hosts without a helper run the official upgrade only.",
            if automatic_aur {
                "automatic, without build-file review"
            } else {
                "one foreground review at a time"
            }
        );
        let allowed: Vec<_> = hosts
            .iter()
            .filter(|host| reboots.contains(&host.address))
            .map(|host| host.target())
            .collect();
        if allowed.is_empty() {
            println!("{line} May reboot if packages change: none");
        } else {
            println!("{line} May reboot if packages change ({}):", allowed.len());
            for target in allowed {
                println!("{line}   {target}");
            }
        }
        Ok(
            confirm_default_yes(&format!("{prompt} Start batch update"))?.then_some(Self {
                workers,
                automatic_aur,
            }),
        )
    }
}

pub(crate) struct Report<'a> {
    pub(crate) results: Vec<(String, ResultKind)>,
    pub(crate) review: Vec<(usize, &'a Host)>,
}

impl<'a> Report<'a> {
    fn record(&mut self, host: &'a Host, result: Completion) -> bool {
        let target = host.target();
        let (label, kind, proceed) = match result {
            Ok(kind) => (target, kind, true),
            Err(Issue::Failed(message)) => {
                eprintln!("[{target}] Needs review: {message}");
                self.review.push((self.results.len(), host));
                (
                    format!("{target} (needs review)"),
                    ResultKind::Failed,
                    false,
                )
            }
            Err(Issue::Uncertain(message)) => {
                eprintln!("[{target}] {message}; check the host before retrying");
                (
                    format!("{target} (outcome unknown)"),
                    ResultKind::Failed,
                    false,
                )
            }
        };
        self.results.push((label, kind));
        proceed
    }
}

type Completion = Result<ResultKind, Issue>;

enum Issue {
    Failed(String),
    Uncertain(String),
}

impl From<String> for Issue {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

struct OfficialUpdated<'a> {
    host: &'a Host,
    auth: Arc<Auth>,
    sudo_auth: Arc<Auth>,
    before: String,
    aur: Aur,
    reboot: bool,
}

enum Event<'a> {
    Progress(&'static str),
    AwaitingAur(OfficialUpdated<'a>),
    Complete(Completion),
}

fn show_progress(host: &Host, message: &str) {
    println!("{} {}  {message}", menu_marks().0, host.target());
}

pub(crate) fn run<'a>(
    hosts: &[&'a Host],
    credentials: &Credentials,
    reboots: &HashSet<String>,
    options: Options,
) -> Report<'a> {
    menu_title("Batch progress");
    let mut report = Report {
        results: Vec::new(),
        review: Vec::new(),
    };
    let (priority, regular) = hosts.split_at(hosts.partition_point(|host| host.priority));
    for (index, host) in priority.iter().enumerate() {
        let event = update_host(host, credentials, reboots, options, |message| {
            show_progress(host, message);
        });
        let result = match event {
            Event::AwaitingAur(updated) => interactive_aur(updated),
            Event::Complete(result) => result,
            Event::Progress(_) => unreachable!(),
        };
        if !report.record(host, result) {
            eprintln!("Priority machine needs attention; remaining batch updates did not start.");
            report.results.extend(
                priority[index + 1..]
                    .iter()
                    .chain(regular)
                    .map(|host| (host.target(), ResultKind::Skipped)),
            );
            return report;
        }
    }

    let mut results: Vec<_> = (0..regular.len()).map(|_| None).collect();
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        for _ in 0..options.workers.min(regular.len()) {
            let send = send.clone();
            let next = &next;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&host) = regular.get(index) else {
                        break;
                    };
                    let event = update_host(host, credentials, reboots, options, |message| {
                        let _ = send.send((index, Event::Progress(message)));
                    });
                    let _ = send.send((index, event));
                }
            });
        }
        drop(send);
        for (index, event) in receive {
            match event {
                Event::Progress(message) => show_progress(regular[index], message),
                Event::AwaitingAur(updated) => results[index] = Some(interactive_aur(updated)),
                Event::Complete(result) => results[index] = Some(result),
            }
        }
    });
    for (&host, result) in regular.iter().zip(results) {
        report.record(host, result.expect("worker completed"));
    }
    report
}

fn update_host<'a>(
    host: &'a Host,
    credentials: &Credentials,
    reboots: &HashSet<String>,
    options: Options,
    progress: impl Fn(&'static str),
) -> Event<'a> {
    let updated = (|| -> Result<OfficialUpdated<'_>, Issue> {
        progress("Checking SSH, clock and package lock");
        let auth = credentials.for_host(host);
        connect_batch(host, &auth).map_err(|err| err.to_string())?;
        batch_preflight(host, &auth)?;
        let aur = batch_aur(host, &auth)?;
        let before = package_state(host, &auth)?;
        let sudo_auth = credentials.for_sudo(host, &auth);
        progress("Updating official packages");
        let command = sudo_command(host, &auth, "sudo -n -- pacman -Syu --noconfirm");
        package_stage(
            command,
            Some(sudo_auth.password()),
            "official package update",
        )?;
        Ok(OfficialUpdated {
            host,
            auth,
            sudo_auth,
            before,
            aur,
            reboot: reboots.contains(&host.address),
        })
    })();
    let updated = match updated {
        Ok(updated) => updated,
        Err(issue) => return Event::Complete(Err(issue)),
    };
    if let Some(command) = updated.aur.automatic_command() {
        if !options.automatic_aur {
            return Event::AwaitingAur(updated);
        }
        progress("Updating AUR packages without review");
        let command = format!("sudo -k || exit $?; exec {command} </dev/null");
        if let Err(issue) = package_stage(
            batch_ssh(host, &command, false, &updated.auth),
            None,
            "automatic AUR update",
        ) {
            return Event::Complete(Err(issue));
        }
    } else {
        progress("AUR not checked: no helper detected");
        match has_foreign_packages(host, &updated.auth) {
            Ok(false) => {}
            Ok(true) => return Event::Complete(Err(Issue::Failed(
                "official packages updated; foreign packages present without an AUR helper; reboot deferred".into(),
            ))),
            Err(err) => return Event::Complete(Err(err.into())),
        }
    }
    Event::Complete(finish(updated, progress))
}

fn interactive_aur(updated: OfficialUpdated<'_>) -> Completion {
    let host = updated.host;
    show_progress(
        host,
        &format!("Interactive AUR review ({})", updated.aur.label()),
    );
    if !confirm_default_yes(&format!(
        "{} Review AUR updates on {} now",
        menu_marks().1,
        host.target()
    ))? {
        return Err(Issue::Failed("AUR review deferred; machine left on".into()));
    }
    batch_preflight(updated.host, &updated.auth)?;
    let command = sized_interactive_command(updated.aur.stage());
    let status = batch_ssh(updated.host, &command, true, &updated.auth)
        .status()
        .map_err(|err| Issue::Failed(format!("could not start AUR review: {err}")))?;
    if let Some(issue) = stage_failure(status, "interactive AUR update") {
        return Err(issue);
    }
    finish(updated, |message| show_progress(host, message))
}

fn sudo_command(host: &Host, auth: &Auth, action: &str) -> Command {
    // Only sudo validation can read the credential. AUR runs in a separate
    // session after invalidating the credential, with no password on stdin.
    let command = format!(
        "sudo -k || exit $?; trap 'sudo -k' 0; \
         sudo -n -v >/dev/null 2>&1 || sudo -S -p '' -v || exit $?; \
         exec </dev/null; {action}"
    );
    batch_ssh(host, &command, false, auth)
}

fn package_stage(command: Command, password: Option<&[u8]>, label: &str) -> Result<(), Issue> {
    let output = package_output(command, password)
        .map_err(|err| Issue::Uncertain(format!("{label}: {err}")))?;
    let Some(issue) = stage_failure(output.status, label) else {
        return Ok(());
    };
    match issue {
        Issue::Failed(message) => {
            let diagnostic = [&output.stderr, &output.stdout]
                .into_iter()
                .find_map(|stream| {
                    String::from_utf8_lossy(stream)
                        .lines()
                        .rev()
                        .find(|line| !line.trim().is_empty())
                        .map(|line| {
                            line.trim()
                                .chars()
                                .filter(|ch| !ch.is_control())
                                .take(250)
                                .collect::<String>()
                        })
                });
            Err(Issue::Failed(match diagnostic {
                Some(diagnostic) => format!("{message}: {diagnostic}"),
                None => message,
            }))
        }
        uncertain => Err(uncertain),
    }
}

fn stage_failure(status: ExitStatus, label: &str) -> Option<Issue> {
    if status.success() {
        None
    } else if status.code() == Some(255) || status.code().is_none() {
        Some(Issue::Uncertain(format!(
            "{label}: SSH session interrupted"
        )))
    } else {
        Some(Issue::Failed(format!("{label} failed ({status})")))
    }
}

fn package_state(host: &Host, auth: &Auth) -> Result<String, String> {
    // Keep the full package list on the host; the bounded check reads only its digest.
    let command = "packages=$(LC_ALL=C pacman -Q) || exit $?; \
                   sorted=$(printf '%s\\n' \"$packages\" | LC_ALL=C sort) || exit $?; \
                   printf '%s\\n' \"$sorted\" | sha256sum";
    let output = bounded_output(batch_ssh(host, command, false, auth), None)
        .map_err(|err| format!("could not check installed packages: {err}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let digest = text.split_whitespace().next().unwrap_or_default();
    if !output.status.success()
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("could not verify installed packages".into());
    }
    Ok(digest.to_owned())
}

fn has_foreign_packages(host: &Host, auth: &Auth) -> Result<bool, String> {
    let command = batch_ssh(host, "LC_ALL=C pacman -Qmq", false, auth);
    let output = bounded_output(command, None)
        .map_err(|err| format!("could not check foreign packages: {err}"))?;
    let has_packages = !output.stdout.trim_ascii().is_empty();
    if output.status.success()
        || (output.status.code() == Some(1) && !has_packages && output.stderr.is_empty())
    {
        Ok(has_packages)
    } else {
        Err("could not check foreign packages; reboot deferred".into())
    }
}

fn finish(updated: OfficialUpdated<'_>, progress: impl Fn(&'static str)) -> Completion {
    let OfficialUpdated {
        host,
        auth,
        sudo_auth,
        before,
        reboot,
        ..
    } = updated;
    let after = package_state(host, &auth).map_err(Issue::Uncertain)?;
    if after == before {
        progress("No package changes");
        return Ok(ResultKind::Unchanged);
    }
    if !reboot {
        progress("Updated; leaving machine on");
        return Ok(ResultKind::RebootPending);
    }
    let boot_id = batch_boot_id(host, &auth)?;
    let requested = Instant::now();
    progress("Updated; requesting reboot and verifying");
    let result = bounded_output(
        sudo_command(host, &auth, "sudo -n -- reboot"),
        Some(sudo_auth.password()),
    );
    match result {
        Ok(output) if output.status.success() || output.status.code() == Some(255) => {}
        Err(err) if err.kind() == io::ErrorKind::TimedOut => {}
        Ok(output) => {
            return Err(Issue::Failed(format!(
                "reboot request failed ({})",
                output.status
            )));
        }
        Err(err) => return Err(Issue::Uncertain(format!("reboot request: {err}"))),
    }
    if wait_for_reboot(&boot_id, requested, || batch_boot_id(host, &auth)) {
        progress("Reboot verified; SSH is available");
        Ok(ResultKind::Done)
    } else {
        Err(Issue::Uncertain("reboot not verified".into()))
    }
}

use crate::{
    aur::Aur,
    auth::Auth,
    batch,
    inventory::{Host, load_hosts},
    kartouche::{Steps, Style},
    picker::{self, Preset},
    results::{ResultKind, print_results, report_attention},
    ssh::{Credentials, boot_id, check_host, connect_account, prepare_sudo, reboot, shutdown, ssh},
    ui::{
        Color, ask, choose_action_accounts, choose_optional_accounts, confirm, confirm_default_yes,
        interactive, pretty_menu, select_hosts, stderr_color, stdout_color,
    },
    update::{UpdateOutcome, update},
};
use std::{
    collections::HashSet,
    io,
    io::Write,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const REBOOT_TIMEOUT: Duration = Duration::from_secs(300);

fn start_host_steps(kind: &str, hosts: &[&Host]) -> Steps {
    let labels: Vec<_> = hosts
        .iter()
        .map(|host| format!("{kind} {}", host.target()))
        .collect();
    let names: Vec<_> = labels.iter().map(String::as_str).collect();
    io::stdout().flush().expect("failed to flush host output");
    Steps::start(Style::Dots, &names)
}

fn finish_host_steps(steps: &mut Steps, results: &[(String, ResultKind)]) {
    io::stdout().flush().expect("failed to flush host output");
    if hosts_completed_successfully(results) {
        steps.done(None);
    } else {
        steps.fail(Some("review per-host results"));
    }
}

fn hosts_completed_successfully(results: &[(String, ResultKind)]) -> bool {
    results
        .iter()
        .all(|(_, result)| matches!(result, ResultKind::Done | ResultKind::Unchanged))
}

fn choose_personal_reboots(hosts: &[&Host]) -> Result<HashSet<String>, String> {
    let personal: Vec<&Host> = hosts.iter().copied().filter(|host| host.personal).collect();
    if personal.is_empty() {
        return Ok(HashSet::new());
    }
    println!("Personal machines selected for update:");
    for host in &personal {
        println!("  {}", host.target());
    }
    println!("If packages change, which personal machines may reboot?:");
    println!("  1. Do not reboot any personal machines (default/safest)");
    println!("  2. Reboot all personal machines with package changes");
    println!("  3. Choose personal machines individually");
    let answer = ask("Choice [1]: ")?;
    let choice = if answer.is_empty() {
        1
    } else {
        answer.parse::<usize>().map_err(|_| "invalid selection")?
    };
    personal_reboot_selection(&personal, choice, |host| {
        confirm(&format!(
            "Allow reboot of {} if packages change",
            host.target()
        ))
    })
}

fn personal_reboot_selection(
    personal: &[&Host],
    choice: usize,
    mut allow: impl FnMut(&Host) -> Result<bool, String>,
) -> Result<HashSet<String>, String> {
    Ok(match choice {
        1 => HashSet::new(),
        2 => personal.iter().map(|host| host.address.clone()).collect(),
        3 => {
            let mut selected = HashSet::new();
            for host in personal {
                if allow(host)? {
                    selected.insert(host.address.clone());
                }
            }
            selected
        }
        _ => return Err("invalid selection".into()),
    })
}

pub(crate) fn run_inventory(path: &Path) -> Result<(), String> {
    let hosts = load_hosts(path)?;
    let (selected, preset) = if interactive() {
        let Some(selection) = picker::select(path, &hosts)? else {
            return Ok(());
        };
        selection
    } else {
        (select_hosts(&hosts)?, Preset::default())
    };
    let routine = pretty_menu(
        "Routine",
        &[
            "Check all selected hosts (read-only), then optionally update",
            "Update (interactive)",
            "Reboot (parallel, verify)",
            "Shutdown (parallel)",
            "Run command (sequential)",
            "Update (batch)",
        ],
        Some(1),
    )?;
    let selected = match routine {
        2..=4 | 6 => choose_action_accounts(
            &selected,
            match routine {
                2 | 6 => "update",
                3 => "reboot",
                _ => "shut down",
            },
        )?,
        1 | 5 => choose_optional_accounts(&selected)?,
        _ => unreachable!(),
    };
    println!(
        "Selected: {}",
        selected
            .iter()
            .map(|h| h.target())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut update_reboots = if matches!(routine, 2 | 6) && interactive() {
        let Some(allowed) = picker::reboots(&selected, &preset)? else {
            return Ok(());
        };
        Some(allowed)
    } else {
        None
    };
    let batch = if routine == 6 {
        let reboots = update_reboot_permissions(&selected, update_reboots.take())?;
        let Some(options) = batch::Options::choose(&selected, &reboots)? else {
            return Ok(());
        };
        Some((options, reboots))
    } else {
        None
    };
    let confirmed = match routine {
        1 => confirm_default_yes("Start read-only checks"),
        2 => confirm("Update the selected hosts"),
        3 => confirm("Continue to reboot confirmation"),
        4 => confirm("Continue to shutdown confirmation"),
        5 => confirm("Continue to command entry"),
        6 => Ok(true),
        _ => unreachable!(),
    }?;
    if !confirmed {
        return Ok(());
    }
    let command = if routine == 5 {
        let input = ask("Remote command (runs as SSH user): ")?;
        if input.trim().is_empty() {
            return Err("empty command".into());
        }
        println!("Command: {input}");
        if !confirm("Run this command on the selected hosts")? {
            return Ok(());
        }
        Some(input)
    } else {
        None
    };
    if routine == 3 && !confirm("Reboot ALL selected hosts now (interrupts running work)")? {
        return Ok(());
    }
    if routine == 4 && !confirm("Send shutdown to ALL selected hosts? This is irreversible")? {
        return Ok(());
    }
    let mut credentials = Credentials::prompt(path)?;
    if routine == 1 {
        return check_then_optionally_update(&selected, &mut credentials, &preset);
    }
    let results = match routine {
        2 => run_updates(
            &selected,
            &mut credentials,
            &update_reboot_permissions(&selected, update_reboots)?,
        )?,
        3 => run_reboot(&selected, &mut credentials)?,
        4 => run_shutdown(&selected, &mut credentials)?,
        5 => run_commands(&selected, command.as_deref().unwrap(), &mut credentials),
        6 => {
            let (options, reboots) = batch.expect("batch configuration");
            run_batch(&selected, &mut credentials, &reboots, options)?
        }
        _ => unreachable!(),
    };
    print_results(&results);
    report_attention(&results)
}

fn reboot_may_have_started(status: &io::Result<std::process::ExitStatus>) -> bool {
    match status {
        Ok(status) => status.success() || status.code() == Some(255),
        Err(err) => err.kind() == io::ErrorKind::TimedOut,
    }
}

fn run_reboot(
    selected: &[&Host],
    credentials: &mut Credentials,
) -> Result<Vec<(String, ResultKind)>, String> {
    let mut results = Vec::new();
    let mut ready = Vec::new();
    let mut steps = start_host_steps("reboot preflight", selected);
    for (i, host) in selected.iter().enumerate() {
        if i > 0 {
            io::stdout().flush().expect("failed to flush host output");
            steps.next();
        }
        match connect_account(host, credentials) {
            Ok((name, auth)) => {
                println!("Found {name} ({})", host.target());
                match boot_id(host, &auth).and_then(|before| {
                    prepare_sudo(host, &auth, credentials).map(|sudo_auth| (sudo_auth, before))
                }) {
                    Ok((sudo_auth, before)) => {
                        ready.push(((*host).clone(), name, auth, sudo_auth, before));
                    }
                    Err(err) => {
                        eprintln!(
                            "{}",
                            stderr_color(&format!("{}: {err}", host.target()), Color::Red)
                        );
                        results.push((host.target(), ResultKind::Failed));
                    }
                }
            }
            Err(err) => {
                eprintln!(
                    "{}",
                    stderr_color(&format!("{}: {err}", host.target()), Color::Red)
                );
                results.push((host.target(), err.kind));
            }
        }
    }
    println!(
        "Sending reboot requests to {} reachable host(s).",
        ready.len()
    );
    let mut pending = Vec::new();
    for batch in ready.chunks(8) {
        let handles: Vec<_> = batch
            .iter()
            .cloned()
            .map(|(host, name, auth, sudo_auth, before)| {
                thread::spawn(move || {
                    let requested = Instant::now();
                    let status = reboot(&host, &auth, &sudo_auth);
                    (host, name, auth, before, requested, status)
                })
            })
            .collect();
        for handle in handles {
            let (host, name, auth, before, requested, status) =
                handle.join().map_err(|_| "reboot worker panicked")?;
            let label = format!("{name} ({})", host.target());
            if reboot_may_have_started(&status) {
                pending.push(PendingReboot {
                    result_index: results.len(),
                    host,
                    auth,
                    before,
                    requested,
                });
                results.push((label, ResultKind::Unknown)); // Replaced after verification.
            } else {
                eprintln!(
                    "{}",
                    stderr_color(
                        &format!("{label}: reboot request failed: {status:?}"),
                        Color::Red
                    )
                );
                results.push((label, ResultKind::Failed));
            }
        }
    }
    verify_pending_reboots(&pending, &mut results)?;
    finish_host_steps(&mut steps, &results);
    Ok(results)
}

fn run_shutdown(
    selected: &[&Host],
    credentials: &mut Credentials,
) -> Result<Vec<(String, ResultKind)>, String> {
    let mut results = Vec::new();
    // Preflight runs one host at a time; shutdown requests are dispatched together.
    let mut ready = Vec::new();
    let mut steps = start_host_steps("shutdown preflight", selected);
    for (i, host) in selected.iter().enumerate() {
        if i > 0 {
            io::stdout().flush().expect("failed to flush host output");
            steps.next();
        }
        match connect_account(host, credentials) {
            Ok((name, auth)) => {
                println!("Found {name} ({})", host.target());
                match prepare_sudo(host, &auth, credentials) {
                    Ok(sudo_auth) => ready.push(((*host).clone(), name, auth, sudo_auth)),
                    Err(err) => {
                        eprintln!(
                            "{}",
                            stderr_color(&format!("{}: {err}", host.target()), Color::Red)
                        );
                        results.push((host.target(), ResultKind::Failed));
                    }
                }
            }
            Err(e) => {
                eprintln!(
                    "{}",
                    stderr_color(&format!("{}: {e}", host.target()), Color::Red)
                );
                results.push((host.target(), e.kind));
            }
        }
    }
    println!(
        "Sending shutdown requests to {} reachable host(s).",
        ready.len()
    );
    for batch in ready.chunks(8) {
        let handles: Vec<_> = batch
            .iter()
            .cloned()
            .map(|(host, name, auth, sudo_auth)| {
                thread::spawn(move || {
                    // -n must fail instead of prompting in a concurrent, headless session.
                    let status = shutdown(&host, &auth, &sudo_auth);
                    (format!("{name} ({})", host.target()), status)
                })
            })
            .collect();
        for handle in handles {
            let (name, status) = handle.join().map_err(|_| "shutdown worker panicked")?;
            let result = match status {
                Ok(s) if s.success() => ResultKind::Requested,
                // Connection loss or a stalled SSH reply could mean shutdown started OR failed.
                Ok(s) if s.code() == Some(255) => ResultKind::Unknown,
                Err(err) if err.kind() == io::ErrorKind::TimedOut => ResultKind::Unknown,
                _ => ResultKind::Failed,
            };
            results.push((name, result));
        }
    }
    finish_host_steps(&mut steps, &results);
    Ok(results)
}

fn run_commands(
    selected: &[&Host],
    command: &str,
    credentials: &mut Credentials,
) -> Vec<(String, ResultKind)> {
    let mut results = Vec::new();
    let mut steps = start_host_steps("command", selected);
    for (i, host) in selected.iter().enumerate() {
        if i > 0 {
            io::stdout().flush().expect("failed to flush host output");
            steps.next();
        }
        let (label, result) = match connect_account(host, credentials) {
            Err(e) => {
                eprintln!(
                    "{}",
                    stderr_color(&format!("{}: {e}", host.target()), Color::Red)
                );
                (host.target(), e.kind)
            }
            Ok((name, auth)) => {
                println!("Found {name} ({})", host.target());
                let status = ssh(host, command, true, &auth).status();
                (
                    format!("{name} ({})", host.target()),
                    if status.is_ok_and(|s| s.success()) {
                        ResultKind::Done
                    } else {
                        ResultKind::Failed
                    },
                )
            }
        };
        results.push((label, result));
    }
    finish_host_steps(&mut steps, &results);
    results
}

fn check_then_optionally_update(
    selected: &[&Host],
    credentials: &mut Credentials,
    preset: &Preset,
) -> Result<(), String> {
    let mut checked = Vec::new();
    let mut ready = Vec::new();
    let mut steps = start_host_steps("check", selected);
    for (i, host) in selected.iter().enumerate() {
        if i > 0 {
            io::stdout().flush().expect("failed to flush host output");
            steps.next();
        }
        match connect_account(host, credentials) {
            Ok((name, auth)) => {
                let label = format!("{name} ({})", host.target());
                match check_host(host, &auth, credentials) {
                    Ok(aur) => {
                        println!(
                            "{label}: {} SSH, clock, pacman lock, boot ID; AUR: {}",
                            stdout_color("OK", Color::Green),
                            stdout_color(
                                aur.label(),
                                if matches!(aur, Aur::None) {
                                    Color::Yellow
                                } else {
                                    Color::Green
                                }
                            )
                        );
                        ready.push(*host);
                        checked.push((label, ResultKind::Done));
                    }
                    Err(err) => {
                        eprintln!("{}", stderr_color(&format!("{label}: {err}"), Color::Red));
                        checked.push((label, ResultKind::Failed));
                    }
                }
            }
            Err(err) => {
                eprintln!(
                    "{}",
                    stderr_color(&format!("{}: {err}", host.target()), Color::Red)
                );
                checked.push((host.target(), err.kind));
            }
        }
    }
    finish_host_steps(&mut steps, &checked);
    print_results(&checked);
    if ready.is_empty() {
        println!(
            "{}",
            stdout_color(
                "No hosts passed the read-only check; no updates were started.",
                Color::Yellow
            )
        );
        return report_attention(&checked);
    }
    let ready = choose_action_accounts(&ready, "update")?;
    println!(
        "Update order: {}",
        ready
            .iter()
            .map(|h| h.target())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let batch = interactive()
        && pretty_menu(
            "Update mode",
            &[
                "Interactive — one machine at a time",
                "Batch — parallel updates",
            ],
            Some(1),
        )? == 2;
    if !batch
        && !confirm(&format!(
            "Update these {} checked host(s); reboot only if packages change, in this order",
            ready.len()
        ))?
    {
        return report_attention(&checked);
    }
    let reboots = if interactive() {
        let Some(allowed) = picker::reboots(&ready, preset)? else {
            return report_attention(&checked);
        };
        Some(allowed)
    } else {
        None
    };
    let reboots = update_reboot_permissions(&ready, reboots)?;
    let batch_results = if batch {
        let Some(options) = batch::Options::choose(&ready, &reboots)? else {
            return report_attention(&checked);
        };
        run_batch(&ready, credentials, &reboots, options)?
    } else {
        run_updates(&ready, credentials, &reboots)?
    };
    let mut results: Vec<_> = checked
        .into_iter()
        .filter(|(_, result)| !matches!(result, ResultKind::Done))
        .collect();
    results.extend(batch_results);
    print_results(&results);
    report_attention(&results)
}

struct PendingReboot {
    result_index: usize,
    host: Host,
    auth: Arc<Auth>,
    before: String,
    requested: Instant,
}

fn update_reboot_permissions(
    hosts: &[&Host],
    update_reboots: Option<HashSet<String>>,
) -> Result<HashSet<String>, String> {
    if let Some(allowed) = update_reboots {
        return Ok(allowed);
    }
    let mut allowed = choose_personal_reboots(hosts)?;
    allowed.extend(
        hosts
            .iter()
            .filter(|host| !host.personal)
            .map(|host| host.address.clone()),
    );
    Ok(allowed)
}

fn run_batch(
    hosts: &[&Host],
    credentials: &mut Credentials,
    reboots: &HashSet<String>,
    options: batch::Options,
) -> Result<Vec<(String, ResultKind)>, String> {
    let mut report = batch::run(hosts, credentials, reboots, options);
    if interactive() && !report.review.is_empty() {
        print_results(&report.results);
        if confirm("Review flagged machines interactively now")? {
            for (index, host) in report.review {
                if confirm(&format!("Review and retry {} interactively", host.target()))? {
                    let result = run_updates(&[host], credentials, reboots)?;
                    report.results[index] = result.into_iter().next().expect("single-host review");
                }
            }
        }
    }
    Ok(report.results)
}

fn run_updates(
    hosts: &[&Host],
    credentials: &mut Credentials,
    reboots: &HashSet<String>,
) -> Result<Vec<(String, ResultKind)>, String> {
    let mut results = Vec::new();
    let mut pending = Vec::new();
    let mut steps = start_host_steps("update", hosts);
    for (i, host) in hosts.iter().enumerate() {
        if i > 0 {
            io::stdout().flush().expect("failed to flush host output");
            steps.next();
        }
        let (label, outcome, auth) = match connect_account(host, credentials) {
            Ok((name, auth)) => {
                println!("Found {name} ({})", host.target());
                let outcome = match prepare_sudo(host, &auth, credentials) {
                    Ok(sudo_auth) => {
                        update(host, &auth, &sudo_auth, reboots.contains(&host.address))?
                    }
                    Err(err) => {
                        eprintln!(
                            "{}",
                            stderr_color(&format!("{}: {err}", host.target()), Color::Red)
                        );
                        UpdateOutcome::Complete(ResultKind::Failed)
                    }
                };
                (format!("{name} ({})", host.target()), outcome, Some(auth))
            }
            Err(err) => {
                eprintln!(
                    "{}",
                    stderr_color(&format!("{}: {err}", host.target()), Color::Red)
                );
                (host.target(), UpdateOutcome::Complete(err.kind), None)
            }
        };
        match outcome {
            UpdateOutcome::Complete(result) => results.push((label, result)),
            UpdateOutcome::RebootRequested { before, requested } => {
                let auth = auth.expect("connected for update");
                if host.priority {
                    println!(
                        "Verifying priority reboot of {} before continuing...",
                        host.target()
                    );
                    let result = verify_reboot(host, &auth, &before, requested);
                    results.push((label, result));
                    if matches!(result, ResultKind::Failed) {
                        eprintln!(
                            "{}",
                            stderr_color(
                                "Priority reboot not confirmed; remaining updates will not start.",
                                Color::Red,
                            )
                        );
                        for remaining in &hosts[i + 1..] {
                            results.push((remaining.target(), ResultKind::Skipped));
                        }
                        break;
                    }
                } else {
                    println!(
                        "Reboot requested for {}; confirmation deferred.",
                        host.target()
                    );
                    pending.push(PendingReboot {
                        result_index: results.len(),
                        host: (*host).clone(),
                        auth,
                        before,
                        requested,
                    });
                    results.push((label, ResultKind::Unknown)); // Replaced after verification.
                }
            }
        }
    }
    verify_pending_reboots(&pending, &mut results)?;
    finish_host_steps(&mut steps, &results);
    Ok(results)
}

fn verify_pending_reboots(
    pending: &[PendingReboot],
    results: &mut [(String, ResultKind)],
) -> Result<(), String> {
    if !pending.is_empty() {
        println!("\nVerifying {} reboot(s) in parallel...", pending.len());
    }
    for batch in pending.chunks(8) {
        let workers: Vec<_> = batch
            .iter()
            .map(|reboot| {
                let host = reboot.host.clone();
                let auth = Arc::clone(&reboot.auth);
                let before = reboot.before.clone();
                let requested = reboot.requested;
                let index = reboot.result_index;
                thread::spawn(move || (index, verify_reboot(&host, &auth, &before, requested)))
            })
            .collect();
        for worker in workers {
            let (index, result) = worker
                .join()
                .map_err(|_| "reboot verification worker panicked")?;
            results[index].1 = result;
        }
    }
    Ok(())
}

fn verify_reboot(host: &Host, auth: &Auth, before: &str, requested: Instant) -> ResultKind {
    verify_reboot_with(host, before, requested, || boot_id(host, auth))
}

fn verify_reboot_with(
    host: &Host,
    before: &str,
    requested: Instant,
    read_boot_id: impl FnMut() -> Result<String, String>,
) -> ResultKind {
    if wait_for_reboot(before, requested, read_boot_id) {
        println!(
            "{}",
            stdout_color(
                &format!("{} rebooted and SSH is available.", host.target()),
                Color::Green
            )
        );
        ResultKind::Done
    } else {
        eprintln!(
            "{}",
            stderr_color(
                &format!(
                    "{}: reboot not confirmed within {} seconds",
                    host.target(),
                    REBOOT_TIMEOUT.as_secs()
                ),
                Color::Red,
            )
        );
        ResultKind::Failed
    }
}

pub(crate) fn wait_for_reboot(
    before: &str,
    requested: Instant,
    mut read_boot_id: impl FnMut() -> Result<String, String>,
) -> bool {
    loop {
        // Try immediately, even when other updates took longer than the timeout.
        if let Ok(after) = read_boot_id()
            && after != before
        {
            return true;
        }
        if requested.elapsed() >= REBOOT_TIMEOUT {
            return false;
        }
        thread::sleep(
            Duration::from_secs(5).min(REBOOT_TIMEOUT.saturating_sub(requested.elapsed())),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn reboot_disconnect_or_timeout_requires_verification() {
        for status in [0, 255] {
            assert!(reboot_may_have_started(&Ok(
                std::process::ExitStatus::from_raw(status << 8)
            )));
        }
        assert!(reboot_may_have_started(&Err(io::Error::from(
            io::ErrorKind::TimedOut
        ))));
        assert!(!reboot_may_have_started(&Ok(
            std::process::ExitStatus::from_raw(1 << 8)
        )));
        assert!(!reboot_may_have_started(&Err(io::Error::from(
            io::ErrorKind::BrokenPipe
        ))));
    }

    #[test]
    fn personal_reboot_choices_only_allow_explicitly_selected_ips() {
        let first = Host {
            address: "192.0.2.1".into(),
            fallback_ips: vec![],
            active_address: Default::default(),
            user: "owner".into(),
            groups: vec!["laptops_".into()],
            priority: false,
            personal: true,
            preselect: true,
        };
        let second = Host {
            address: "192.0.2.2".into(),
            ..first.clone()
        };
        let hosts = [&first, &second];
        assert!(
            personal_reboot_selection(&hosts, 1, |_| panic!("must not prompt"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            personal_reboot_selection(&hosts, 2, |_| panic!("must not prompt"))
                .unwrap()
                .len(),
            2
        );
        let selected =
            personal_reboot_selection(&hosts, 3, |host| Ok(host.address == "192.0.2.2")).unwrap();
        assert_eq!(selected, HashSet::from(["192.0.2.2".into()]));
        assert!(personal_reboot_selection(&hosts, 4, |_| panic!("must not prompt")).is_err());
    }

    #[test]
    fn steps_do_not_finish_green_for_unverified_or_failed_hosts() {
        let success = vec![
            ("done".into(), ResultKind::Done),
            ("unchanged".into(), ResultKind::Unchanged),
        ];
        assert!(hosts_completed_successfully(&success));
        for status in [
            ResultKind::RebootPending,
            ResultKind::Skipped,
            ResultKind::Unreachable,
            ResultKind::Requested,
            ResultKind::Failed,
            ResultKind::Unknown,
        ] {
            assert!(!hosts_completed_successfully(&[("host".into(), status)]));
        }
    }

    #[test]
    fn deferred_reboot_checks_even_after_timeout_and_requires_new_boot_id() {
        let host = Host {
            address: "192.0.2.1".into(),
            fallback_ips: vec![],
            active_address: Default::default(),
            user: "admin".into(),
            groups: vec!["servers".into()],
            priority: false,
            personal: false,
            preselect: true,
        };
        let requested = Instant::now() - REBOOT_TIMEOUT - Duration::from_secs(1);
        assert!(matches!(
            verify_reboot_with(&host, "old", requested, || Ok("new".into())),
            ResultKind::Done
        ));
        assert!(matches!(
            verify_reboot_with(&host, "old", requested, || Ok("old".into())),
            ResultKind::Failed
        ));
    }
}

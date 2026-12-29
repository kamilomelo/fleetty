use crate::{
    auth::sha256_fingerprint,
    inventory::load_hosts,
    ui::{ask, interactive},
};
use std::{
    collections::{BTreeSet, HashSet},
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    net::IpAddr,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(crate) fn inventory_known_hosts(inventory: &Path) -> Result<Option<PathBuf>, String> {
    let sidecar = inventory.with_extension("known_hosts");
    let file_error = |err: io::Error| format!("{}: {err}", sidecar.display());
    match fs::symlink_metadata(&sidecar) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(file_error(err)),
    }
    let path = sidecar.canonicalize().map_err(file_error)?;
    if !fs::metadata(&path).map_err(file_error)?.is_file() {
        return Err(format!(
            "{}: expected a regular known_hosts file",
            sidecar.display()
        ));
    }
    File::open(&path).map_err(file_error)?;
    Ok(Some(path))
}

pub(crate) fn import(source: &Path, inventory: &Path) -> Result<(), String> {
    let hosts = load_hosts(inventory)?;
    let addresses: HashSet<_> = hosts
        .iter()
        .flat_map(|host| std::iter::once(&host.address).chain(&host.fallback_ips))
        .map(|ip| ip.parse::<IpAddr>().expect("validated inventory IP"))
        .collect();
    let source_error = |err: io::Error| format!("{}: {err}", source.display());
    let metadata = match fs::metadata(source) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "{}: host-key export not found. Pass the path to an existing file containing verified OpenSSH public host keys.",
                source.display()
            ));
        }
        Err(err) => return Err(source_error(err)),
    };
    if !metadata.is_file() {
        return Err(format!(
            "{}: expected a verified OpenSSH known_hosts export",
            source.display()
        ));
    }
    let text = fs::read_to_string(source).map_err(source_error)?;
    let records = matching_records(&text, &addresses)
        .map_err(|err| format!("{}: {err}", source.display()))?;
    if records.is_empty() {
        return Err(format!(
            "{}: no host keys match enabled inventory addresses",
            source.display()
        ));
    }
    fingerprints(&records).map_err(|err| format!("{}: {err}", source.display()))?;

    let destination = match inventory_known_hosts(inventory)? {
        Some(path) => path,
        None => personal_known_hosts()?,
    };
    let imported = append_keys(&destination, &records)
        .map_err(|err| format!("{}: {err}", destination.display()))?;
    println!(
        "Imported {imported} host key(s) into {}.",
        destination.display()
    );
    Ok(())
}

fn personal_known_hosts() -> Result<PathBuf, String> {
    let home = env::var_os("HOME")
        .filter(|path| !path.is_empty())
        .ok_or("HOME is unset")?;
    Ok(PathBuf::from(home).join(".ssh/known_hosts"))
}

fn fields(line: &str) -> Option<(&str, &str, &str)> {
    let mut words = line.split_whitespace();
    let names = words.next()?;
    if names.starts_with(['#', '@']) {
        return None;
    }
    Some((names, words.next()?, words.next()?))
}

fn matching_records(text: &str, addresses: &HashSet<IpAddr>) -> Result<BTreeSet<String>, String> {
    let mut records = BTreeSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (names, key_type, key) = fields(line)
            .ok_or_else(|| format!("line {}: expected IP, key type, and public key", i + 1))?;
        for name in names.split(',') {
            let (ip, port) = endpoint(name).ok_or_else(|| {
                format!(
                    "line {}: expected a literal IP address with an optional port",
                    i + 1
                )
            })?;
            if addresses.contains(&ip) {
                let endpoint = port.map_or_else(|| ip.to_string(), |port| format!("[{ip}]:{port}"));
                records.insert(format!("{endpoint} {key_type} {key}"));
            }
        }
    }
    Ok(records)
}

fn endpoint(name: &str) -> Option<(IpAddr, Option<u16>)> {
    if let Some((ip, port)) = name.strip_prefix('[').and_then(|s| s.split_once("]:")) {
        let port = port.parse().ok().filter(|port| *port != 0)?;
        return Some((ip.parse().ok()?, Some(port)));
    }
    Some((name.parse().ok()?, None))
}

fn fingerprints(records: &BTreeSet<String>) -> Result<Vec<String>, String> {
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = tempfile::tempfile().map_err(|err| err.to_string())?;
    for record in records {
        writeln!(input, "{record}").map_err(|err| err.to_string())?;
    }
    input
        .seek(SeekFrom::Start(0))
        .map_err(|err| err.to_string())?;
    let check = Command::new("ssh-keygen")
        .args(["-l", "-E", "sha256", "-f", "-"])
        .stdin(Stdio::from(input))
        .output()
        .map_err(|err| format!("could not validate public keys with ssh-keygen: {err}"))?;
    let fingerprints: Vec<_> = String::from_utf8_lossy(&check.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1).and_then(sha256_fingerprint))
        .map(str::to_owned)
        .collect();
    if !check.status.success() || fingerprints.len() != records.len() {
        return Err("the export contains an invalid OpenSSH public key".into());
    }
    Ok(fingerprints)
}

fn append_keys(destination: &Path, records: &BTreeSet<String>) -> io::Result<usize> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(destination.parent().expect("known_hosts has a directory"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NONBLOCK)
        .open(destination)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("expected a regular known_hosts file"));
    }
    file.lock()?;
    let current_meta = fs::metadata(destination)?;
    if current_meta.dev() != meta.dev() || current_meta.ino() != meta.ino() {
        return Err(io::Error::other(
            "known_hosts changed during import; retry the import",
        ));
    }
    let mut original = Vec::new();
    file.read_to_end(&mut original)?;
    let existing = String::from_utf8_lossy(&original);
    let existing: HashSet<_> = existing
        .lines()
        .filter_map(fields)
        .flat_map(|(names, key_type, key)| {
            names
                .split(',')
                .map(move |name| format!("{name} {key_type} {key}"))
        })
        .collect();
    let added: Vec<_> = records
        .iter()
        .filter(|record| !existing.contains(*record))
        .collect();
    if added.is_empty() {
        return Ok(0);
    }
    let mut update = String::new();
    if !original.is_empty() && !original.ends_with(b"\n") {
        update.push('\n');
    }
    for record in &added {
        update.push_str(record);
        update.push('\n');
    }
    file.write_all(update.as_bytes())?;
    Ok(added.len())
}

struct ChangedKey<'a> {
    name: &'a str,
    address: IpAddr,
    port: u16,
    fingerprint: &'a str,
    file: &'a Path,
    line: usize,
}

fn changed_key<'a>(address: &str, stderr: &'a str) -> Option<ChangedKey<'a>> {
    if !stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || stderr.contains("REVOKED HOST KEY")
    {
        return None;
    }
    let name = stderr.lines().find_map(|line| {
        line.strip_prefix("Host key for ")?
            .split_once(" has changed")
            .map(|(name, _)| name)
    })?;
    let (ip, port) = endpoint(name)?;
    if ip != address.parse::<IpAddr>().ok()? {
        return None;
    }
    let fingerprint = stderr
        .lines()
        .skip_while(|line| !line.starts_with("The fingerprint for the "))
        .nth(1)
        .and_then(sha256_fingerprint)?;
    let (file, line) = stderr.lines().find_map(|line| {
        line.strip_prefix("Offending ")?
            .split_once(" key in ")?
            .1
            .rsplit_once(':')
    })?;
    let line = line.trim().parse::<usize>().ok()?.checked_sub(1)?;
    Some(ChangedKey {
        name,
        address: ip,
        port: port.unwrap_or(22),
        fingerprint,
        file: Path::new(file),
        line,
    })
}

pub(crate) fn confirm_host_key(prompt: &str) -> Result<bool, String> {
    let answer = ask(&format!("{prompt} [Y/n]: "))?;
    Ok(answer.is_empty() || answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

pub(crate) fn repair(
    address: &str,
    stderr: &str,
    inventory_file: Option<&Path>,
    verified_export: Option<&Path>,
) -> Result<bool, String> {
    let Some(change) = changed_key(address, stderr) else {
        return Ok(false);
    };
    let path = repair_path(change.file, inventory_file)?;
    let original = fs::read_to_string(&path).map_err(|err| err.to_string())?;
    let line = original
        .split_inclusive('\n')
        .nth(change.line)
        .ok_or("the reported known_hosts entry no longer exists")?;
    let (names, _, _) = fields(line).ok_or("the reported entry is not an individual host key")?;
    if !names.split(',').any(|name| name == change.name) && !names.starts_with("|1|") {
        return Err(
            "automatic repair requires a literal or hashed entry for the affected address".into(),
        );
    }
    let lookup = Command::new("ssh-keygen")
        .args(["-F", change.name, "-f"])
        .arg(&path)
        .output()
        .map_err(|err| format!("could not look up the stale host key: {err}"))?;
    let expected = format!(": line {}", change.line + 1);
    if !lookup.status.success()
        || !String::from_utf8_lossy(&lookup.stdout)
            .lines()
            .any(|line| line.starts_with("# Host ") && line.trim_end().ends_with(&expected))
    {
        return Err("the reported entry no longer matches the affected address".into());
    }

    let provisioned = match verified_export {
        Some(export) => verified_replacement(&change, export)?,
        None => None,
    };
    let key = if let Some(key) = provisioned {
        key
    } else {
        if !interactive() {
            return Ok(false);
        }
        println!(
            "WARNING: SSH host key changed for {}. This could be a different machine.\nNew fingerprint: {}",
            change.name, change.fingerprint
        );
        if !confirm_host_key(&format!(
            "Replace the saved key in {} and retry?",
            path.display()
        ))? {
            return Ok(false);
        }
        scan_verified_key(&change)?
    };

    let updated = replace_record(&original, &change, &key)?;
    save_repair(&path, &original, &updated).map_err(|err| format!("{}: {err}", path.display()))?;
    println!(
        "{address}: replaced the saved host key in {}; retrying.",
        path.display()
    );
    Ok(true)
}

fn repair_path(reported: &Path, inventory_file: Option<&Path>) -> Result<PathBuf, String> {
    let path = reported
        .canonicalize()
        .map_err(|err| format!("{}: {err}", reported.display()))?;
    let allowed = if let Some(inventory_file) = inventory_file {
        path == inventory_file
    } else {
        let personal = personal_known_hosts()?;
        [personal.as_path(), &personal.with_file_name("known_hosts2")]
            .iter()
            .any(|candidate| {
                candidate
                    .canonicalize()
                    .is_ok_and(|candidate| candidate == path)
            })
    };
    if !allowed {
        return Err(format!(
            "{}: automatic repair only updates the inventory or default personal known_hosts file",
            path.display()
        ));
    }
    let meta = fs::metadata(&path).map_err(|err| err.to_string())?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(format!(
            "{}: expected a regular known_hosts file owned by the current user",
            path.display()
        ));
    }
    Ok(path)
}

fn verified_replacement(change: &ChangedKey<'_>, export: &Path) -> Result<Option<String>, String> {
    match fs::metadata(export) {
        Ok(meta) if !meta.is_file() => {
            return Err(format!(
                "{}: expected a verified public-key export",
                export.display()
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", export.display())),
    }
    let text = fs::read_to_string(export).map_err(|err| format!("{}: {err}", export.display()))?;
    let records = matching_records(&text, &HashSet::from([change.address]))
        .map_err(|err| format!("{}: {err}", export.display()))?;
    select_verified_key(change, records)
}

fn scan_verified_key(change: &ChangedKey<'_>) -> Result<String, String> {
    let result = Command::new("ssh-keyscan")
        .args([
            "-T",
            "5",
            "-p",
            &change.port.to_string(),
            &change.address.to_string(),
        ])
        .output()
        .map_err(|err| format!("could not read the replacement key: {err}"))?;
    let records = String::from_utf8_lossy(&result.stdout)
        .lines()
        .filter_map(fields)
        .filter(|(name, _, _)| *name == change.name)
        .map(|(name, key_type, key)| format!("{name} {key_type} {key}"))
        .collect();
    select_verified_key(change, records)?.ok_or_else(|| {
        "no public key matched the verified fingerprint; saved keys left alone".into()
    })
}

fn select_verified_key(
    change: &ChangedKey<'_>,
    mut records: BTreeSet<String>,
) -> Result<Option<String>, String> {
    records.retain(|record| fields(record).is_some_and(|(name, _, _)| name == change.name));
    let hashes = fingerprints(&records)?;
    Ok(records
        .into_iter()
        .zip(hashes)
        .find_map(|(record, hash)| (hash == change.fingerprint).then_some(record)))
}

fn replace_record(original: &str, change: &ChangedKey<'_>, record: &str) -> Result<String, String> {
    let (_, kind, key) = fields(record).ok_or("invalid verified replacement key")?;
    let mut lines = original.split_inclusive('\n');
    let mut updated: String = lines.by_ref().take(change.line).collect();
    let stale = lines.next().ok_or("the stale key disappeared")?;
    let (names, old_key) = stale
        .trim_start()
        .split_once(char::is_whitespace)
        .ok_or("invalid stale host key")?;
    let name = if names.starts_with("|1|") && !names.contains(',') {
        names
    } else {
        let kept: Vec<_> = names
            .split(',')
            .filter(|name| *name != change.name)
            .collect();
        if kept.len() == names.split(',').count() {
            return Err("the stale key does not name the affected address".into());
        }
        if !kept.is_empty() {
            updated.push_str(&kept.join(","));
            updated.push(' ');
            updated.push_str(old_key.trim_end());
            updated.push('\n');
        }
        change.name
    };
    updated.push_str(&format!("{name} {kind} {key}\n"));
    updated.extend(lines);
    Ok(updated)
}

fn save_repair(path: &Path, original: &str, updated: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other(
            "known_hosts is no longer a regular file owned by the current user",
        ));
    }
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().expect("canonical path has a parent"))?;
    temp.write_all(updated.as_bytes())?;
    temp.as_file().set_permissions(meta.permissions())?;
    temp.as_file().sync_all()?;
    file.lock()?;
    let mut current = String::new();
    file.read_to_string(&mut current)?;
    let current_meta = fs::symlink_metadata(path)?;
    if !current_meta.is_file()
        || current_meta.dev() != meta.dev()
        || current_meta.ino() != meta.ino()
        || current != original
    {
        return Err(io::Error::other(
            "known_hosts changed during verification; retry the run",
        ));
    }
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_export_repairs_the_offending_port_and_preserves_other_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = dir.path().join("fleet.known_hosts");
        let export = dir.path().join("fleet.verified-host-keys");
        let old_key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIC8KRWHBSXeP0RXetKZI0TPXzU/cRPP8iRv3zHQ0dAO6";
        let mut keygen = Command::new("ssh-keygen");
        let fixture_key = dir.path().join("fixture-key");
        assert!(
            keygen
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&fixture_key)
                .status()
                .unwrap()
                .success()
        );
        let public_key = fs::read_to_string(fixture_key.with_extension("pub")).unwrap();
        let new_key = public_key
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let record = format!("[192.0.2.1]:2222 {new_key}");
        let fingerprint = fingerprints(&BTreeSet::from([record.clone()]))
            .unwrap()
            .remove(0);
        let original =
            format!("# keep this\n[192.0.2.1]:2222,other {old_key}\n192.0.2.1 {old_key}\n");
        fs::write(&known_hosts, &original).unwrap();
        fs::write(&export, format!("{record}\n")).unwrap();
        let warning = format!(
            "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\n\
             The fingerprint for the ED25519 key sent by the remote host is\n\
             {fingerprint}.\n\
             Offending ED25519 key in {}:2\n\
             Host key for [192.0.2.1]:2222 has changed and you have requested strict checking.\n\
             Host key verification failed.",
            known_hosts.display()
        );

        assert!(!repair("192.0.2.2", &warning, Some(&known_hosts), Some(&export)).unwrap());
        assert_eq!(fs::read_to_string(&known_hosts).unwrap(), original);
        assert!(repair("192.0.2.1", &warning, Some(&known_hosts), Some(&export)).unwrap());
        assert_eq!(
            fs::read_to_string(&known_hosts).unwrap(),
            format!("# keep this\nother {old_key}\n{record}\n192.0.2.1 {old_key}\n")
        );
    }
}

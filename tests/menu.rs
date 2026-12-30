use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

#[test]
fn bare_command_opens_menu_and_creates_private_inventory_for_editing() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config");
    let binary = env!("CARGO_BIN_EXE_fleetty");
    let mut child = Command::new(binary)
        .env("XDG_CONFIG_HOME", &config)
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("VISUAL", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"\n3\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let banner = format!(
        "\n╭─ ● fleetty  v{}\n╰─❯ your fleet, one terminal\n\n",
        env!("CARGO_PKG_VERSION")
    );
    assert!(String::from_utf8_lossy(&output.stderr).starts_with(&banner));
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("Inventory:"));
    assert!(String::from_utf8_lossy(&output.stdout).contains(
        "╭─ ● Fleetty\n├─ 1. Run routines\n├─ 2. Edit inventory\n├─ 3. Exit\n╰─❯ Choice [2]:"
    ));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Choice [1]:"));
    let directory = config.join("fleetty");
    let inventory = directory.join("inventory.toml");
    assert_eq!(
        fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&inventory).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(fs::read_to_string(inventory).unwrap().contains("# [pcs]"));
}

#[test]
fn linux_console_uses_ascii_banner() {
    let binary = env!("CARGO_BIN_EXE_fleetty");
    let config = tempfile::tempdir().unwrap();
    let directory = config.path().join("fleetty");
    fs::create_dir(&directory).unwrap();
    fs::write(
        directory.join("inventory.toml"),
        "[pcs]\n\"192.0.2.1\" = \"admin\"\n",
    )
    .unwrap();
    let mut child = Command::new(binary)
        .env("XDG_CONFIG_HOME", config.path())
        .env("TERM", "linux")
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"\n1\n1\nn\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).starts_with(&format!(
            "\n,- * fleetty  v{}\n`-> your fleet, one terminal\n\n",
            env!("CARGO_PKG_VERSION")
        ))
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(
        ",- * Fleetty\n|- 1. Run routines\n|- 2. Edit inventory\n|- 3. Exit\n`-> Choice [1]:"
    ));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Start read-only checks"));
}

#[test]
fn bulk_host_keys_import_only_enabled_addresses_and_preserve_existing_entries() {
    let home = tempfile::tempdir().unwrap();
    let inventory = home.path().join("inventory.toml");
    fs::write(
        &inventory,
        r#"
        [servers]
        "192.0.2.1" = { users = "admin", fallback_ips = ["2001:db8::1"] }
        "192.0.2.2" = { users = "admin", disabled = true }
        "#,
    )
    .unwrap();
    let export = home.path().join("verified");
    let public_key =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIC8KRWHBSXeP0RXetKZI0TPXzU/cRPP8iRv3zHQ0dAO6";
    let import = || {
        Command::new(env!("CARGO_BIN_EXE_fleetty"))
            .env("HOME", home.path())
            .arg("--import-host-keys")
            .arg(&export)
            .arg(&inventory)
            .output()
            .unwrap()
    };
    let personal = home.path().join(".ssh/known_hosts");
    let missing = import();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("host-key export not found"));
    assert!(!personal.exists());

    fs::write(
        &export,
        format!("192.0.2.1 {public_key}\n2001:db8::1 ssh-ed25519 invalid\n"),
    )
    .unwrap();
    assert!(!import().status.success());
    assert!(!personal.exists());

    fs::write(
        &export,
        format!("192.0.2.1,[2001:db8::1]:2222 {public_key}\n192.0.2.2 {public_key}\n192.0.2.3 {public_key}\n"),
    )
    .unwrap();
    assert!(import().status.success());
    let expected = format!("192.0.2.1 {public_key}\n[2001:db8::1]:2222 {public_key}\n");
    assert_eq!(fs::read_to_string(&personal).unwrap(), expected);
    let repeated = import();
    assert!(repeated.status.success());
    assert!(String::from_utf8_lossy(&repeated.stdout).contains("Imported 0"));
    assert_eq!(fs::read_to_string(&personal).unwrap(), expected);

    let sidecar = inventory.with_extension("known_hosts");
    fs::write(&sidecar, "# unrelated existing entry").unwrap();
    assert!(import().status.success());
    assert_eq!(
        fs::read_to_string(sidecar).unwrap(),
        format!("# unrelated existing entry\n{expected}")
    );
    assert_eq!(fs::read_to_string(&personal).unwrap(), expected);
}

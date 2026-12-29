use std::{
    io::Write,
    os::unix::{fs::symlink, net::UnixListener},
    process::Command,
    thread,
};

#[test]
fn password_prompt_uses_local_socket_and_rejects_other_prompts() {
    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join("ssh-askpass");
    let binary = env!("CARGO_BIN_EXE_fleetty");
    symlink(binary, &helper).unwrap();
    let socket = dir.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let worker = thread::spawn(move || {
        let (mut connection, _) = listener.accept().unwrap();
        connection.write_all(b"test-only-secret\n").unwrap();
    });
    let output = Command::new(&helper)
        .arg("user@host's password:")
        .env("FLEETTY_ASKPASS_SOCKET", &socket)
        .output()
        .unwrap();
    worker.join().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"test-only-secret\n");

    let rejected = Command::new(&helper)
        .arg("Are you sure you want to continue connecting?")
        .env("FLEETTY_ASKPASS_SOCKET", &socket)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());

    let fingerprint = "SHA256:0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefg";
    let prompt = format!(
        "The authenticity of host '192.0.2.1' can't be established.\n\
         ED25519 key fingerprint is: {fingerprint}.\n\
         A known_hosts file can have password in its path.\n\
         Are you sure you want to continue connecting (yes/no/[fingerprint])? "
    );
    let mut first_use = Command::new(&helper);
    first_use
        .arg(prompt)
        .env("FLEETTY_ASKPASS_SOCKET", &socket)
        .env_remove("FLEETTY_VERIFIED_HOST_FINGERPRINT");
    let rejected = first_use.output().unwrap();
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());
    let stderr = String::from_utf8(rejected.stderr).unwrap();
    assert!(stderr.contains(&format!("SSH key fingerprint is: {fingerprint}")));
    assert!(stderr.contains("SSH host key needs first-use verification"));

    let rejected = first_use
        .env("FLEETTY_VERIFIED_HOST_FINGERPRINT", "yes")
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(rejected.stdout.is_empty());

    let changed = first_use
        .env(
            "FLEETTY_VERIFIED_HOST_FINGERPRINT",
            fingerprint.replace('0', "1"),
        )
        .output()
        .unwrap();
    assert!(!changed.status.success());
    assert!(changed.stdout.is_empty());

    let accepted = first_use
        .env("FLEETTY_VERIFIED_HOST_FINGERPRINT", fingerprint)
        .output()
        .unwrap();
    assert!(accepted.status.success());
    assert_eq!(accepted.stdout, format!("{fingerprint}\n").as_bytes());
}

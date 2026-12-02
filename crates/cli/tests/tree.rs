use std::process::{Command, Output};

fn slashfs(args: &[&str], network: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_slashfs"));
    command
        .args(args)
        .env(
            "SLASHFS_CLERK_ISSUER",
            "https://clerk.never-signed-in.invalid",
        )
        .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
        .env("SLASHFS_COORDINATOR_URL", "http://127.0.0.1:9")
        .env_remove("SLASHFS_AGENT_TOKEN")
        .env_remove("SLASHFS_WORKSPACE")
        // Without `open` or `xdg-open` on the PATH, a `login` can't open a browser
        .env("PATH", "");
    match network {
        Some(network) => command.env("SLASHFS_NETWORK", network),
        None => command.env_remove("SLASHFS_NETWORK"),
    };
    command.output().expect("run slashfs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The commands listed under "Commands:" in `slashfs <args> --help`
fn commands(args: &[&str]) -> Vec<String> {
    let mut args = args.to_vec();
    args.push("--help");
    let output = slashfs(&args, None);
    assert!(output.status.success(), "{args:?}: {}", stderr(&output));
    stdout(&output)
        .lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect()
}

#[test]
fn both_oses_offer_the_same_command_tree() {
    assert_eq!(
        commands(&[]),
        [
            "login",
            "logout",
            "whoami",
            "mount",
            "unmount",
            "status",
            "recovery-key",
            "drives",
            "completions",
            "version",
            "help",
        ]
    );
    assert_eq!(commands(&["recovery-key"]), ["show", "restore", "help"]);
    assert_eq!(
        commands(&["drives"]),
        ["list", "get", "create", "seed", "help"]
    );
}

#[test]
fn every_command_has_help() {
    for args in [
        &["login"][..],
        &["logout"],
        &["whoami"],
        &["mount"],
        &["unmount"],
        &["status"],
        &["recovery-key"],
        &["recovery-key", "show"],
        &["recovery-key", "restore"],
        &["drives"],
        &["drives", "list"],
        &["drives", "get"],
        &["drives", "create"],
        &["drives", "seed"],
        &["completions"],
        &["version"],
    ] {
        let mut with_help = args.to_vec();
        with_help.push("--help");
        let output = slashfs(&with_help, None);

        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        assert!(stdout(&output).contains("Usage: slashfs"), "{args:?}");
    }
}

#[test]
fn no_command_takes_a_network_flag() {
    for args in [
        &["login", "--network", "testnet"][..],
        &["whoami", "--network", "testnet"],
        &["mount", "--network", "testnet", "Drive"],
        &["recovery-key", "show", "--network", "testnet"],
        &["drives", "list", "--network", "testnet"],
        &["drives", "create", "--network", "testnet", "Photos"],
        &["drives", "seed", "--network", "testnet", "my-docs", "."],
    ] {
        let output = slashfs(args, None);

        assert!(!output.status.success(), "{args:?} succeeded");
        assert!(
            stderr(&output).contains("unexpected argument '--network'"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn the_old_flat_commands_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_str().unwrap();
    for args in [
        &["recover"][..],
        &["recovery-key"],
        &["init"],
        &["init", "Photos"],
        &["seed", "my-docs", dir],
        &["cat", "my-docs", "a.txt"],
        &["drives"],
    ] {
        let output = slashfs(args, None);

        assert!(!output.status.success(), "{args:?} succeeded");
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
fn slashfs_network_takes_only_mainnet_or_testnet() {
    for wrong in ["", "galileo", "Testnet", "main"] {
        let output = slashfs(&["whoami"], Some(wrong));

        assert!(!output.status.success(), "{wrong:?} was accepted");
        let stderr = stderr(&output);
        assert!(stderr.contains("SLASHFS_NETWORK"), "{wrong:?}: {stderr}");
        assert!(
            stderr.contains("`mainnet` or `testnet`"),
            "{wrong:?}: {stderr}"
        );
    }
}

#[test]
fn a_mount_with_a_wrong_network_stops_before_touching_the_mountpoint() {
    let mountpoint = tempfile::tempdir().unwrap();
    std::fs::write(mountpoint.path().join("keep.txt"), b"mine").unwrap();

    let output = slashfs(
        &["mount", "Drive", mountpoint.path().to_str().unwrap()],
        Some("galileo"),
    );

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("SLASHFS_NETWORK"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn status_and_unmount_ignore_slashfs_network() {
    let output = slashfs(&["status"], Some("galileo"));
    assert!(
        !stderr(&output).contains("SLASHFS_NETWORK"),
        "{}",
        stderr(&output)
    );

    let dir = tempfile::tempdir().unwrap();
    let output = slashfs(&["unmount", dir.path().to_str().unwrap()], Some("galileo"));
    assert!(
        stderr(&output).contains("no slashfs Drive is mounted at"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_network_without_built_in_services_names_the_overrides() {
    let output = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(["login", "--no-browser"])
        .env("SLASHFS_NETWORK", "mainnet")
        .env_remove("SLASHFS_AGENT_TOKEN")
        .env_remove("SLASHFS_CLERK_ISSUER")
        .env_remove("SLASHFS_CLERK_CLIENT_ID")
        .env_remove("SLASHFS_COORDINATOR_URL")
        .output()
        .expect("run slashfs");

    assert!(!output.status.success());
    let stderr = stderr(&output);
    #[cfg(target_os = "macos")]
    assert!(stderr.contains("SLASHFS_CLERK_ISSUER"), "{stderr}");
    #[cfg(target_os = "linux")]
    assert!(stderr.contains("SLASHFS_AGENT_TOKEN"), "{stderr}");
}

#[test]
#[cfg(target_os = "linux")]
fn account_commands_on_linux_say_there_is_no_secret_store() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_str().unwrap();
    for args in [
        &["login"][..],
        &["login", "--no-browser"],
        &["logout"],
        &["whoami"],
        &["recovery-key", "show"],
        &["recovery-key", "restore"],
        &["drives", "list"],
        &["drives", "get", "my-docs"],
        &["drives", "create", "Photos"],
        &["drives", "seed", "my-docs", dir],
        &["drives", "seed", "--dry-run", "my-docs", dir],
    ] {
        let output = slashfs(args, None);

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = stderr(&output);
        assert!(stderr.contains("no secret store"), "{args:?}: {stderr}");
        assert!(stderr.contains("SLASHFS_AGENT_TOKEN"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
#[cfg(target_os = "macos")]
fn login_without_a_browser_prints_the_sign_in_url_instead() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(["login", "--no-browser"])
        .env("SLASHFS_CLERK_ISSUER", "https://clerk.never-used.invalid")
        .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
        .env("SLASHFS_COORDINATOR_URL", "http://127.0.0.1:9")
        .env_remove("SLASHFS_AGENT_TOKEN")
        .env_remove("SLASHFS_NETWORK")
        // A login that tried to open a browser would fail without `open` on the PATH
        .env("PATH", "")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run slashfs login");

    let mut stderr = child.stderr.take().unwrap();
    let mut seen = Vec::new();
    let found = loop {
        let mut chunk = [0u8; 1024];
        let n = std::io::Read::read(&mut stderr, &mut chunk).unwrap();
        if n == 0 {
            break false;
        }
        seen.extend_from_slice(&chunk[..n]);
        if String::from_utf8_lossy(&seen).contains("ssh -L") {
            break true;
        }
    };
    child.kill().unwrap();
    let _ = child.wait();

    let seen = String::from_utf8_lossy(&seen);
    assert!(found, "{seen}");
    assert!(
        seen.contains("https://clerk.never-used.invalid/oauth/authorize?"),
        "{seen}"
    );
    assert!(seen.contains("redirect_uri=http"), "{seen}");
}

#[test]
fn completions_print_a_script_for_each_shell() {
    for (shell, marker) in [
        ("bash", "complete -F"),
        ("zsh", "#compdef slashfs"),
        ("fish", "complete -c slashfs"),
    ] {
        let output = slashfs(&["completions", shell], None);

        assert!(output.status.success(), "{shell}: {}", stderr(&output));
        assert!(stdout(&output).contains(marker), "{shell}");
        assert!(stdout(&output).contains("recovery-key"), "{shell}");
        assert!(stdout(&output).contains("drives"), "{shell}");
    }

    let output = slashfs(&["completions", "powershell"], None);
    assert!(!output.status.success());
}

#[test]
fn version_prints_the_same_as_the_version_flag() {
    let command = slashfs(&["version"], None);
    let flag = slashfs(&["--version"], None);

    assert!(command.status.success());
    assert_eq!(stdout(&command), stdout(&flag));
    assert_eq!(
        stdout(&command),
        format!("slashfs {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn quiet_still_prints_errors() {
    let dir = tempfile::tempdir().unwrap();
    let output = slashfs(&["-q", "unmount", dir.path().to_str().unwrap()], None);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("no slashfs Drive is mounted at"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn quiet_and_yes_are_global_flags() {
    for args in [
        &["status", "-q"][..],
        &["-q", "status"],
        &["status", "--quiet", "--yes"],
        &["-y", "status"],
    ] {
        let output = slashfs(args, None);

        assert!(
            !stderr(&output).contains("unexpected argument"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn the_workspace_is_a_global_flag_and_slashfs_workspace() {
    for args in [
        &["-w", "personal", "status"][..],
        &["--workspace", "personal", "status"],
        &["status", "-w", "personal"],
        &["status", "--workspace=personal"],
        &["drives", "-w", "personal", "get", "../x"],
        &["drives", "get", "../x", "--workspace", "personal"],
    ] {
        let output = slashfs(args, None);

        assert!(
            !stderr(&output).contains("unexpected argument"),
            "{args:?}: {}",
            stderr(&output)
        );
    }

    let output = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(["drives", "get", "my-docs"])
        .env("SLASHFS_WORKSPACE", "../ws")
        .env_remove("SLASHFS_AGENT_TOKEN")
        .env_remove("SLASHFS_NETWORK")
        .output()
        .expect("run slashfs");

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(!stderr.contains("unexpected argument"), "{stderr}");
    assert!(
        stderr.contains("\"../ws\" can't name a Workspace"),
        "{stderr}"
    );
}

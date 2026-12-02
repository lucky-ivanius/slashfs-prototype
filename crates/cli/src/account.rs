use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use slashfs_client::Network;
use slashfs_client::agents::{AGENT_TOKEN_ENV, AgentToken};
use slashfs_client::devices;
use slashfs_client::drives::{CoordinatorDirectory, DriveDirectory};
use slashfs_client::keys::MasterKeys;
use slashfs_client::network::{Access, Services};
use slashfs_client::recovery::{self, RecoveryKey};
use slashfs_client::seed::{self, SeedProgress};
use slashfs_client::sign_in::{self, SignIn};

use crate::drives;
use crate::signed_in;
use crate::ui::{self, say};

pub fn login(network: Network, no_browser: bool) -> Result<()> {
    let secrets = signed_in::account()?;
    let services = Services::for_network(network)?;
    let sign_in = SignIn::start(&services.clerk)?;
    let url = sign_in.url();
    if no_browser {
        // The URL is what the user asked for, so `-q` doesn't hide it
        eprintln!(
            "slashfs: to sign in to {}, open this URL in a browser:\n\n  {url}\n\nThe browser \
             returns to {} on this machine when you finish. On another machine, forward that \
             port first, such as with `ssh -L {port}:127.0.0.1:{port}`.",
            network.label(),
            sign_in.redirect_uri(),
            port = sign_in.redirect_port(),
        );
    } else {
        say!("slashfs: opening your browser to sign in. If it does not open, visit:\n\n  {url}\n");
        open_in_browser(url)?;
    }
    let account = sign_in.finish(secrets.as_ref())?;
    match account.name {
        Some(name) => say!("slashfs: signed in to {} as {name}.", network.label()),
        None => say!("slashfs: signed in to {}.", network.label()),
    }
    Ok(())
}

fn open_in_browser(url: &str) -> Result<()> {
    const OPENER: &str = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = std::process::Command::new(OPENER)
        .arg(url)
        .status()
        .with_context(|| {
            format!("running `{OPENER}` to show the sign-in page; try `slashfs login --no-browser`")
        })?;
    anyhow::ensure!(
        status.success(),
        "`{OPENER}` could not show the sign-in page; try `slashfs login --no-browser`"
    );
    Ok(())
}

pub fn logout(network: Network) -> Result<()> {
    let secrets = signed_in::account()?;
    let services = Services::for_network(network)?;
    if sign_in::account(&services.clerk, secrets.as_ref())?.is_none() {
        say!("slashfs: you were not signed in to {}.", network.label());
        return Ok(());
    }
    sign_in::sign_out(&services.clerk, secrets.as_ref())?;
    say!("slashfs: signed out of {} on this device.", network.label());
    Ok(())
}

pub fn whoami(network: Network) -> Result<()> {
    if AgentToken::from_env()?.is_some() {
        println!("Agent, signed in with {AGENT_TOKEN_ENV}");
        println!("Network:    {}", network.label());
        return Ok(());
    }
    let secrets = signed_in::account()?;
    let services = Services::for_network(network)?;
    let Some(account) = sign_in::account(&services.clerk, secrets.as_ref())? else {
        bail!(
            "nobody is signed in to {} on this device; run `slashfs login`",
            network.label()
        );
    };
    let directory = CoordinatorDirectory::connect(&services, Arc::clone(&secrets))
        .with_context(|| format!("signing in to {}", network.label()))?;
    let record = directory.account()?;
    let keys = MasterKeys::for_app(&services.clerk, Arc::clone(&secrets));
    let has_master_key = keys.load(&record.user_id)?.is_some();
    let device = devices::stored_device(&services.clerk, secrets.as_ref())?;

    let mut out = std::io::stdout().lock();
    match account.name {
        Some(name) => writeln!(out, "Account:    {name} ({})", record.user_id)?,
        None => writeln!(out, "Account:    {}", record.user_id)?,
    }
    writeln!(out, "Network:    {}", network.label())?;
    match device {
        Some(device) => writeln!(out, "Device ID:  {device}")?,
        None => writeln!(
            out,
            "Device ID:  none yet; this device hasn't opened a Drive"
        )?,
    }
    let master_key = if has_master_key {
        "on this device"
    } else {
        "not on this device; run `slashfs recovery-key restore` to put it here"
    };
    writeln!(out, "Master Key: {master_key}")?;
    Ok(())
}

pub fn show_recovery_key(network: Network) -> Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let key = recovery::recovery_key(&directory, &keys)?.context(
        "this device has no Master Key yet; run `slashfs init` to set slashfs up, or \
         `slashfs recovery-key restore` to enter your Recovery Key",
    )?;
    say!(
        "slashfs: this is your Recovery Key, as 24 words and as a code. Either one, with your \
         sign-in, opens your Drives on a device that doesn't have your Master Key. Keep a copy \
         somewhere safe.\n"
    );
    print_recovery_key(&key)?;

    // Piped output may never reach a person, so only a terminal can say a copy was kept, and
    // `-y` doesn't answer for them
    if !std::io::stdout().is_terminal() {
        return Ok(());
    }
    if ui::ask("Did you keep a copy of your Recovery Key somewhere safe?")? {
        directory.mark_recovery_key_copied()?;
        say!("slashfs: noted. slashfs won't remind you to copy it again.");
    } else {
        say!("slashfs: run `slashfs recovery-key show` again when you're ready to copy it.");
    }
    Ok(())
}

fn print_recovery_key(key: &RecoveryKey) -> Result<()> {
    let mut out = std::io::stdout().lock();
    for (r, row) in key.words().chunks(4).enumerate() {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, word)| format!("{:>2}. {word:<10}", r * 4 + i + 1))
            .collect();
        writeln!(out, "  {}", line.join(" ").trim_end())?;
    }
    writeln!(out, "\n  {}\n", key.code())?;
    out.flush()?;
    Ok(())
}

pub fn restore_recovery_key(network: Network) -> Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let recovery_key = read_recovery_key()?;
    let recovered = drives::recover(&directory, &keys, &recovery_key)?;
    let names: Vec<String> = recovered
        .drives
        .iter()
        .map(|d| format!("{:?}", d.name))
        .collect();
    say!(
        "slashfs: your Master Key is on this device now. It opens {}.",
        names.join(", ")
    );
    Ok(())
}

fn read_recovery_key() -> Result<String> {
    if std::io::stdin().is_terminal() {
        return rpassword::prompt_password(
            "Recovery Key (the 24 words or the code, not shown as you type): ",
        )
        .context("reading the Recovery Key");
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .context("reading the Recovery Key from stdin")?;
    Ok(text)
}

pub fn init(name: &str, network: Network) -> Result<()> {
    drives::check_name(name)?;
    let (directory, keys) = drives::signed_in(network)?;
    let made = drives::init(&directory, &keys, name)?;
    let name = &made.name;
    say!(
        "slashfs: made Drive {name:?} on {}. Mount it with `slashfs mount {}`.",
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

pub fn seed(name: &str, dir: &Path, network: Network) -> Result<()> {
    drives::check_name(name)?;
    let source = seed::read_folder(dir, |symlink| {
        say!("slashfs: skipping symlink {}", symlink.display());
    })?;
    let secrets = signed_in::account()?;
    let (directory, keys) = slashfs_client::drives::signed_in(network, Arc::clone(&secrets))?;
    let store = slashfs_client::network::connect(network, Access::Write(secrets))?;

    seed::seed_drive(
        &store,
        &directory,
        &keys,
        name,
        &source,
        |progress| match progress {
            SeedProgress::Committing { files } => {
                say!("slashfs: committing {files} file(s) to Drive {name:?}...");
            }
            SeedProgress::Verifying => say!("slashfs: reading every file back to verify..."),
        },
    )?;

    say!(
        "slashfs: seeded and verified {} file(s) in Drive {name:?} on {}. Mount it with \
         `slashfs mount {}`.",
        seed::file_count(&source),
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

pub fn cat(name: &str, workspace: Option<&str>, path: &str, network: Network) -> Result<()> {
    let target = drives::open_signed_in(network, workspace, name)?;
    let head = drives::seeded_head(&target)?;
    let store = slashfs_client::network::connect(network, Access::Read)?;
    let bytes = slashfs_core::cat(&store, &target.drive, head, path)?;

    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

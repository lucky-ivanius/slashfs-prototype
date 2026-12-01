use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use slashfs_client::Network;
use slashfs_client::macos::LegacyKeychain;
use slashfs_client::network::{Access, Services};
use slashfs_client::seed::{self, SeedProgress};
use slashfs_client::sign_in;

use crate::drives;
use crate::signed_in;

pub fn cmd_login(network: Network) -> anyhow::Result<()> {
    let services = Services::for_network(network)?;
    sign_in::login(&services.clerk, &LegacyKeychain, |url| {
        eprintln!(
            "slashfs: opening your browser to sign in. If it does not open, visit:\n\n  {url}\n"
        );
        open_in_browser(url)
    })?;
    eprintln!("slashfs: signed in for {}.", network.label());
    Ok(())
}

fn open_in_browser(url: &str) -> anyhow::Result<()> {
    let status = std::process::Command::new("open")
        .arg(url)
        .status()
        .context("running `open` to show the sign-in page")?;
    anyhow::ensure!(status.success(), "`open` could not show the sign-in page");
    Ok(())
}

pub fn cmd_init(name: &str, network: Network) -> anyhow::Result<()> {
    drives::check_name(name)?;
    let (directory, keys) = drives::signed_in(network)?;
    let made = drives::init(&directory, &keys, name)?;
    let name = &made.name;
    eprintln!(
        "slashfs: made Drive {name:?} on {}. Mount it with `slashfs mount {}`.",
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

pub fn cmd_recover(network: Network) -> anyhow::Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let recovery_key = read_recovery_key()?;
    let recovered = drives::recover(&directory, &keys, &recovery_key)?;
    let names: Vec<String> = recovered
        .drives
        .iter()
        .map(|d| format!("{:?}", d.name))
        .collect();
    eprintln!(
        "slashfs: your Master Key is on this Mac now. It opens {}.",
        names.join(", ")
    );
    Ok(())
}

fn read_recovery_key() -> anyhow::Result<String> {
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

pub fn cmd_recovery_key(network: Network) -> anyhow::Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let key = slashfs_client::recovery::recovery_key(&directory, &keys)?.context(
        "this Mac has no Master Key yet; run `slashfs init` to set slashfs up, or \
         `slashfs recover` to enter your Recovery Key",
    )?;
    eprintln!(
        "slashfs: this is your Recovery Key, as 24 words and as a code. Either one, with your \
         sign-in, opens your Drives on a Mac that doesn't have your Master Key. Keep a copy \
         somewhere safe.\n"
    );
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
    Ok(())
}

pub fn cmd_seed(name: &str, dir: &Path, network: Network) -> anyhow::Result<()> {
    drives::check_name(name)?;
    let source = seed::read_folder(dir, |symlink| {
        eprintln!("slashfs: skipping symlink {}", symlink.display());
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
                eprintln!("slashfs: committing {files} file(s) to Drive {name:?}...");
            }
            SeedProgress::Verifying => eprintln!("slashfs: reading every file back to verify..."),
        },
    )?;

    eprintln!(
        "slashfs: seeded and verified {} file(s) in Drive {name:?} on {}. Mount it with \
         `slashfs mount {}`.",
        seed::file_count(&source),
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

pub fn cmd_cat(
    name: &str,
    workspace: Option<&str>,
    path: &str,
    network: Network,
) -> anyhow::Result<()> {
    let target = drives::open_signed_in(network, workspace, name)?;
    let head = drives::seeded_head(&target)?;
    let store = slashfs_client::network::connect(network, Access::Read)?;
    let bytes = slashfs_core::cat(&store, &target.drive, head, path)?;

    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

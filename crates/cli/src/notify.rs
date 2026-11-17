//! Telling the user something in a macOS notification (SPEC §4.3, ADR-0013).
//!
//! When this binary runs from inside the App bundle, as `slashfs.app/Contents/MacOS/slashfs`,
//! it posts through `UNUserNotificationCenter` as the App, so the notification carries
//! slashfs's name and icon. The App asks the user to allow its notifications during
//! onboarding. Outside an App bundle, as a development build run with `cargo run`, there is
//! no App to post as, so it posts through `osascript`, which shows Script Editor's name.
//!
//! A notification that can't be posted as the App goes through `osascript` instead, unless
//! the user turned slashfs's notifications off. One the user hasn't been asked about yet
//! goes through `osascript` too, so a loss is never told to nobody. A notification never
//! names a file (SPEC §10).

use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationStatus, UNErrorCode, UNErrorDomain, UNMutableNotificationContent,
    UNNotificationRequest, UNNotificationSettings, UNUserNotificationCenter,
};
use rand::RngCore;

/// Every notification's title.
const TITLE: &str = "slashfs";

/// How long posting a notification may take before it is given up on. A notification at
/// logout must not hold the quit up.
const TIMEOUT: Duration = Duration::from_secs(5);

/// How a notification is posted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Poster {
    /// As the App whose bundle this binary is in, through `UNUserNotificationCenter`.
    App,
    /// Through `osascript`.
    Script,
}

impl Poster {
    /// How the `slashfs` binary run as `exe` posts: as the App if it is in the
    /// `Contents/MacOS` folder of an App bundle, and through `osascript` otherwise.
    pub fn for_binary(exe: &Path) -> Self {
        let bundle = exe
            .parent()
            .filter(|dir| dir.file_name().is_some_and(|name| name == "MacOS"))
            .and_then(Path::parent)
            .filter(|dir| dir.file_name().is_some_and(|name| name == "Contents"))
            .filter(|contents| contents.join("Info.plist").is_file())
            .and_then(Path::parent)
            .filter(|bundle| bundle.extension().is_some_and(|ext| ext == "app"));
        match bundle {
            Some(_) => Self::App,
            None => Self::Script,
        }
    }

    /// How this binary posts, by the path it was run as. macOS takes a process for the App
    /// only when it runs from the bundle's own path, so the `PATH` symlink to the binary in
    /// the bundle posts through `osascript`.
    fn for_this_binary() -> Self {
        std::env::current_exe().map_or(Self::Script, |exe| Self::for_binary(&exe))
    }
}

/// Tells the user `message` in a notification titled "slashfs", within a few seconds or not
/// at all.
pub fn notify(message: &str) {
    match Poster::for_this_binary() {
        Poster::App => match post_as_app(message) {
            Ok(()) => {}
            Err(AppPost::TurnedOff) => {
                eprintln!("slashfs: notifications are turned off for slashfs in System Settings");
            }
            Err(AppPost::NotAskedYet) => post_with_script(message),
            Err(AppPost::Failed(why)) => {
                eprintln!("slashfs: could not post a notification as the App ({why})");
                post_with_script(message);
            }
        },
        Poster::Script => post_with_script(message),
    }
}

/// Why a notification wasn't posted as the App.
enum AppPost {
    /// The user turned slashfs's notifications off.
    TurnedOff,
    /// The user hasn't been asked to allow slashfs's notifications yet.
    NotAskedYet,
    /// Anything else, as it is described.
    Failed(String),
}

/// Posts `message` through `UNUserNotificationCenter`, as the App this process belongs to.
fn post_as_app(message: &str) -> Result<(), AppPost> {
    objc2::rc::autoreleasepool(|_| {
        // `currentNotificationCenter` raises an Objective-C exception, which aborts this
        // process, when macOS doesn't take the process for an App's.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return Err(AppPost::Failed("macOS does not see this as the App".into()));
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(TITLE));
        content.setBody(&NSString::from_str(message));
        // A notification with the identifier of one still shown replaces it.
        let mut id = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut id);
        let id = NSString::from_str(&format!("slashfs-{}", crate::agent::hex(&id)));
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);

        let (posted, outcome) = mpsc::sync_channel(1);
        let done = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: the completion handler is passed nil or an NSError that lives for the
            // call.
            let failure = unsafe { error.as_ref() }.map(|error| {
                // SAFETY: `UNErrorDomain` is a constant the framework sets before it is used.
                let domain = unsafe { UNErrorDomain };
                let not_allowed = domain.is_some_and(|d| *error.domain() == *d)
                    && error.code() == UNErrorCode::NotificationsNotAllowed.0;
                if not_allowed {
                    // Settled below, from what the user answered, if anything.
                    AppPost::TurnedOff
                } else {
                    AppPost::Failed(error.localizedDescription().to_string())
                }
            });
            // Nobody waits for a post that took too long.
            let _ = posted.try_send(failure);
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&done));
        match outcome.recv_timeout(TIMEOUT) {
            Ok(None) => Ok(()),
            Ok(Some(AppPost::TurnedOff)) => Err(why_not_allowed(&center)),
            Ok(Some(failure)) => Err(failure),
            Err(_) => Err(AppPost::Failed("macOS did not answer in time".into())),
        }
    })
}

/// Why `center` doesn't let slashfs post: the user turned its notifications off, or hasn't
/// been asked yet.
fn why_not_allowed(center: &UNUserNotificationCenter) -> AppPost {
    let (answered, answer) = mpsc::sync_channel(1);
    let done = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
        // SAFETY: the completion handler is passed settings that live for the call.
        let status = unsafe { settings.as_ref() }.authorizationStatus();
        // Nobody waits for an answer that took too long.
        let _ = answered.try_send(status);
    });
    center.getNotificationSettingsWithCompletionHandler(&done);
    match answer.recv_timeout(TIMEOUT) {
        Ok(UNAuthorizationStatus::NotDetermined) => AppPost::NotAskedYet,
        Ok(_) => AppPost::TurnedOff,
        Err(_) => AppPost::Failed("macOS did not say whether slashfs may post".into()),
    }
}

/// Posts `message` through `osascript`, as Script Editor.
fn post_with_script(message: &str) {
    // The message is passed as an argument, never as script text.
    let child = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            &format!("display notification (item 1 of argv) with title \"{TITLE}\""),
            "-e",
            "end run",
            message,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return;
    };
    let give_up = Instant::now() + TIMEOUT;
    while Instant::now() < give_up {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// Makes the folders of `binary` under `root`, and an `Info.plist` in `plist` if given.
    fn layout(root: &Path, binary: &str, plist: Option<&str>) -> std::path::PathBuf {
        let exe = root.join(binary);
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        if let Some(plist) = plist {
            std::fs::write(root.join(plist), b"<plist/>").unwrap();
        }
        exe
    }

    #[test]
    fn the_binary_inside_the_app_bundle_posts_as_the_app() {
        let root = tempfile::tempdir().unwrap();
        let exe = layout(
            root.path(),
            "slashfs.app/Contents/MacOS/slashfs",
            Some("slashfs.app/Contents/Info.plist"),
        );

        assert_eq!(Poster::for_binary(&exe), Poster::App);
    }

    #[test]
    fn a_binary_outside_an_app_bundle_posts_through_osascript() {
        let root = tempfile::tempdir().unwrap();
        for (binary, plist) in [
            // `cargo run` and `cargo install`.
            ("target/debug/slashfs", None),
            ("bin/slashfs", None),
            // Shaped like a bundle, but not an App's.
            (
                "Tools/Contents/MacOS/slashfs",
                Some("Tools/Contents/Info.plist"),
            ),
            // An App's folders with no Info.plist, which macOS doesn't take for an App.
            ("Half.app/Contents/MacOS/slashfs", None),
        ] {
            let exe = layout(root.path(), binary, plist);

            assert_eq!(Poster::for_binary(&exe), Poster::Script, "{binary}");
        }
    }
}

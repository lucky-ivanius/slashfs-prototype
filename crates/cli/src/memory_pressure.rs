//! Tells a mounted Drive how tight the Mac is on memory (SPEC §5.4.6, §5.5.2).
//!
//! macOS publishes its memory-pressure level as the sysctl `kern.memorystatus_vm_pressure_level`:
//! 1 is normal, 2 is WARN and 4 is CRITICAL. A thread reads it once a second and hands any
//! change to [`DriveView::set_memory_pressure`], which halves the Pending cap and the read
//! cache on WARN and drops them to their floors on CRITICAL.
//!
//! Polling is enough here: the level changes over seconds, and reading it costs one syscall.

use std::sync::{Arc, Weak};
use std::time::Duration;

use slashfs_core::storage::Storage;
use slashfs_core::view::{DriveView, MemoryPressure};

/// How often the level is read.
const POLL: Duration = Duration::from_secs(1);

/// Watches memory pressure for as long as `view` lives. The thread holds only a weak
/// reference, so it never keeps the view alive, and it ends once the view is gone.
pub fn watch<S: Storage + Send + Sync + 'static>(view: &Arc<DriveView<S>>) {
    let view: Weak<DriveView<S>> = Arc::downgrade(view);
    let spawned = std::thread::Builder::new()
        .name("slashfs-memory-pressure".to_string())
        .spawn(move || {
            let mut last = MemoryPressure::Normal;
            while let Some(view) = view.upgrade() {
                let now = read().unwrap_or(MemoryPressure::Normal);
                if now != last {
                    view.set_memory_pressure(now);
                    last = now;
                }
                drop(view);
                std::thread::sleep(POLL);
            }
        });
    if let Err(err) = spawned {
        // The Drive works without it; the Pending cap and the read cache just stay full size.
        eprintln!(
            "slashfs: could not watch memory pressure ({err}); buffers keep their full size."
        );
    }
}

/// The Mac's memory pressure now, or `None` if the sysctl cannot be read.
fn read() -> Option<MemoryPressure> {
    let mut level: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: the sysctl is a C int, and `level`/`len` describe a buffer of exactly that
    // size.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&raw mut level).cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then(|| from_level(level))
}

/// The pressure for a `kern.memorystatus_vm_pressure_level` value. Anything above WARN
/// counts as CRITICAL; anything unknown below it counts as normal.
fn from_level(level: libc::c_int) -> MemoryPressure {
    match level {
        ..=1 => MemoryPressure::Normal,
        2 => MemoryPressure::Warn,
        _ => MemoryPressure::Critical,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sysctl_levels_map_to_normal_warn_and_critical() {
        assert_eq!(from_level(1), MemoryPressure::Normal);
        assert_eq!(from_level(2), MemoryPressure::Warn);
        assert_eq!(from_level(4), MemoryPressure::Critical);
    }

    #[test]
    fn this_mac_reports_a_pressure_level() {
        assert!(read().is_some(), "the sysctl should exist on macOS");
    }
}

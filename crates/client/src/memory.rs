//! Tells a mounted Drive how tight the device is on memory (SPEC §5.4.6, §5.5.2).
//!
//! The platform reports its memory pressure through a [`MemoryPressureSignal`]. A thread
//! reads it every so often and hands any change to [`DriveView::set_memory_pressure`],
//! which halves the Pending cap and the read cache on WARN and drops them to their floors
//! on CRITICAL. Polling is enough: the level changes over seconds.

use std::sync::{Arc, Weak};
use std::time::Duration;

use slashfs_core::Storage;
use slashfs_core::view::DriveView;
pub use slashfs_core::view::MemoryPressure;

/// A platform's memory-pressure level.
pub trait MemoryPressureSignal: Send + Sync {
    /// The device's memory pressure now, or `None` if it can't be read.
    fn level(&self) -> Option<MemoryPressure>;
}

/// Watches `signal` every `every` for as long as `view` lives. The thread holds only a weak
/// reference, so it never keeps the view alive, and it ends once the view is gone.
pub(crate) fn watch<S: Storage + Send + Sync + 'static>(
    view: &Arc<DriveView<S>>,
    signal: Arc<dyn MemoryPressureSignal>,
    every: Duration,
) {
    let view: Weak<DriveView<S>> = Arc::downgrade(view);
    let spawned = std::thread::Builder::new()
        .name("slashfs-memory-pressure".to_string())
        .spawn(move || {
            let mut last = MemoryPressure::Normal;
            while let Some(view) = view.upgrade() {
                let now = signal.level().unwrap_or(MemoryPressure::Normal);
                if now != last {
                    view.set_memory_pressure(now);
                    last = now;
                }
                drop(view);
                std::thread::sleep(every);
            }
        });
    if let Err(error) = spawned {
        // The Drive works without it; the Pending cap and the read cache keep full size.
        tracing::warn!(%error, "could not watch memory pressure; buffers keep their full size");
    }
}

use std::sync::{Arc, Weak};
use std::time::Duration;

use slashfs_core::Storage;
use slashfs_core::view::DriveView;
pub use slashfs_core::view::MemoryPressure;

pub trait MemoryPressureSignal: Send + Sync {
    /// The device's memory pressure now, or `None` if it can't be read
    fn level(&self) -> Option<MemoryPressure>;
}

/// Polls `signal` every `every` on its own thread. The thread holds only a weak reference to
/// `view`, so it ends once the view is dropped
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
        tracing::warn!(%error, "could not watch memory pressure; buffers keep their full size");
    }
}

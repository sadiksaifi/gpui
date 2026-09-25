//! Opt-in, content-free counters of native frame activity, for regression
//! fixtures that must observe a real AppKit run loop.

use std::sync::atomic::{AtomicU64, Ordering};

macro_rules! frame_counters {
    ($(#[doc = $doc:literal] $field:ident => $counter:ident),+ $(,)?) => {
        /// Cumulative process-wide frame activity, available with the
        /// `native-test-support` feature.
        ///
        /// Counters never reset. Each value is read atomically, but a snapshot
        /// is not a transaction across the display-link and main threads.
        /// Fixtures compare snapshots taken after bounded run-loop drains.
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub struct FrameTestSnapshot {
            $(#[doc = $doc] pub $field: u64),+
        }

        #[derive(Clone, Copy)]
        pub(crate) enum Counter {
            $($counter),+
        }

        static COUNTERS: [AtomicU64; [$(stringify!($counter)),+].len()] =
            [const { AtomicU64::new(0) }; [$(stringify!($counter)),+].len()];

        impl FrameTestSnapshot {
            /// Reads the cumulative counters without resetting them.
            pub fn capture() -> Self {
                Self {
                    $($field: COUNTERS[Counter::$counter as usize].load(Ordering::Relaxed)),+
                }
            }
        }
    };
}

frame_counters! {
    /// Display-link ticks delivered to a window, before GPUI decides whether to draw.
    native_vsync_callbacks => NativeVsync,
    /// Frame requests delivered to GPUI, whether or not they draw or present.
    logical_frames => LogicalFrame,
    /// Scenes submitted to the Metal renderer.
    scene_presents => ScenePresent,
    /// Window display links created.
    window_sources_created => WindowSourceCreated,
    /// Window display links invalidated when their window closes.
    window_sources_released => WindowSourceReleased,
}

pub(crate) fn record(counter: Counter) {
    COUNTERS[counter as usize].fetch_add(1, Ordering::Relaxed);
}

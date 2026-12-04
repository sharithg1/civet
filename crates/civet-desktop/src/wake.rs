//! macOS's own wake notification for the Tauri app; the polling detector
//! is [`civet_client::wake`] (re-exported here).

pub use civet_client::wake::*;

/// Also call `on_wake` from the OS wake notification where available
/// (macOS: `NSWorkspaceDidWakeNotification`, delivered on the main thread
/// right after wake, before the next poll tick). Call on the main thread
/// once the app is running; the observer lives for the process.
pub fn observe_os_wake(on_wake: impl Fn() + Send + Sync + 'static) {
    #[cfg(target_os = "macos")]
    macos::observe_did_wake(on_wake);
    #[cfg(not(target_os = "macos"))]
    drop(on_wake);
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
    use objc2_foundation::NSNotification;

    pub(super) fn observe_did_wake(on_wake: impl Fn() + Send + Sync + 'static) {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let block = RcBlock::new(move |_note: NonNull<NSNotification>| on_wake());
        // SAFETY: `NSWorkspaceDidWakeNotification` is an immutable NSString
        // constant exported by AppKit, which is loaded (Tauri runs an
        // NSApplication). `obj` and `queue` are nil, so the block runs
        // synchronously on the posting (main) thread; it only calls a
        // `Send + Sync` closure, so it is sendable as the method requires.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidWakeNotification),
                None,
                None,
                &block,
            )
        };
        // Observe for the life of the process (never removed).
        std::mem::forget(token);
    }
}

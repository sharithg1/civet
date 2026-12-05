//! Keep Mac Awake, like `caffeinate -i`: while on, macOS doesn't idle-sleep
//! this Mac, so agents on "This Mac" keep running and remote panes stay
//! connected when nobody touches the keyboard. The display may still sleep
//! and the screen lock. The status bar's cup toggles it; it starts off at
//! every launch and isn't saved.
//!
//! It is `NSProcessInfo`'s `beginActivityWithOptions:reason:` with
//! `NSActivityUserInitiated`: an IOKit `PreventUserIdleSystemSleep` power
//! assertion (listed by `pmset -g assertions` with [`REASON`]) that also
//! keeps App Nap from throttling Civet in the background. Closing a
//! laptop's lid still sleeps it (unless it is on power with an external
//! display), as with `caffeinate`. The assertion belongs to the process:
//! macOS drops it when Civet quits or crashes.
//!
//! The activity token isn't `Send`, so it lives in a thread-local: call
//! [`set`] and [`is_on`] on one thread (the GPUI main thread). Other
//! platforms: always off.

/// What `pmset -g assertions` shows for Civet while on.
pub const REASON: &str = "Civet: Keep Mac Awake is on";

/// Whether this thread holds the assertion.
pub fn is_on() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::ACTIVITY.with_borrow(Option::is_some)
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Turn it on or off (nothing if already so); returns whether it is on now.
pub fn set(on: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::ACTIVITY.with_borrow_mut(|held| {
            if on != held.is_some() {
                *held = on.then(macos::Activity::begin);
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = on;
    is_on()
}

/// Flip it; returns whether it is on now.
pub fn toggle() -> bool {
    set(!is_on())
}

/// The cup's tooltip.
pub fn label(on: bool) -> &'static str {
    if on {
        "Keeping the Mac awake (click to allow sleep)"
    } else {
        "Keep Mac awake"
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::cell::RefCell;

    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

    thread_local! {
        pub(super) static ACTIVITY: RefCell<Option<Activity>> = const { RefCell::new(None) };
    }

    /// A running activity's token; ends it when dropped.
    pub(super) struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    impl std::fmt::Debug for Activity {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Activity")
        }
    }

    impl Activity {
        pub(super) fn begin() -> Self {
            let reason = NSString::from_str(super::REASON);
            let token = NSProcessInfo::processInfo()
                .beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &reason);
            tracing::info!("keep awake on: no idle sleep");
            Self(token)
        }
    }

    impl Drop for Activity {
        fn drop(&mut self) {
            // SAFETY: `self.0` is the token `beginActivityWithOptions:reason:`
            // returned on the same (shared) process info, ended only here,
            // once: the "correct type" `endActivity:` requires.
            unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
            tracing::info!("keep awake off");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(label(false), "Keep Mac awake");
        assert_eq!(label(true), "Keeping the Mac awake (click to allow sleep)");
    }

    /// This process's lines of `pmset -g assertions`.
    #[cfg(target_os = "macos")]
    fn assertions() -> String {
        let out = std::process::Command::new("pmset")
            .args(["-g", "assertions"])
            .output()
            .expect("pmset");
        let pid = format!("pid {}(", std::process::id());
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.contains(&pid))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn holds_a_sleep_assertion_while_on() {
        assert!(!is_on());
        assert!(set(true));
        assert!(set(true), "on again stays on");
        let held = assertions();
        assert!(
            held.contains("PreventUserIdleSystemSleep") && held.contains(REASON),
            "no assertion while on: {held:?}"
        );
        assert!(!toggle());
        assert!(!is_on());
        assert!(!assertions().contains(REASON), "still held when off");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn always_off_elsewhere() {
        assert!(!set(true));
        assert!(!toggle());
    }
}

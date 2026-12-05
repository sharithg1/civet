//! Native notifications: what the Tauri app's `TauriUi::notify` did with
//! `tauri-plugin-notification`.
//!
//! **When.** civet-client decides (hosts.rs `agent_attention`): an agent
//! pane turned `done` / `needs input`, no Civet window is focused
//! ([`UiEvents::window_focused`], `Client::focused`), and the same pane and
//! status was not notified in the last 10 s. It then calls
//! [`UiEvents::notify`], which `client.rs` forwards as
//! `UiEvent::Notify { title, body }`; the app passes that to [`show`]. The
//! title is the pane's title (else its worktree's folder, else "Pane N"),
//! the body the agent's message (else "Agent finished" / "Agent needs
//! input"). The in-app attention toast and unread dot are the views' job.
//!
//! **How.** Through `NSUserNotificationCenter` (`mac-notification-sys`,
//! the backend notify-rust and so the Tauri plugin use), as Civet
//! (`dev.civet.desktop`). No permission prompt: that API asks for none, as
//! in the Tauri app; the user can turn Civet's notifications off in System
//! Settings → Notifications, where macOS lists the app after the first one.
//! A click brings Civet to the front (macOS activates the app that posted
//! it); nothing else happens, as in the Tauri app (it showed them
//! untracked). Delivery waits up to 2 s for macOS's confirmation, so it runs
//! on a background thread.
//!
//! **Never** (logged instead): in background mode (`CIVET_DEV_BACKGROUND`,
//! dev runs stay off the screen), and when the app does not run from an
//! `.app` bundle (`cargo run`: there is no bundle identifier to post as;
//! the Tauri plugin borrowed Terminal's, we don't).
//!
//! [`UiEvents::window_focused`]: civet_client::events::UiEvents::window_focused
//! [`UiEvents::notify`]: civet_client::events::UiEvents::notify

use std::sync::Arc;

use gpui::{App, AppContext as _, Global};

/// One notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

impl Notification {
    /// `title` (or "Civet" when empty, as the plugin fell back to the
    /// product name) and `body`.
    pub fn new(title: &str, body: &str) -> Self {
        let title = title.trim();
        Self {
            title: if title.is_empty() {
                crate::bundle::APP_NAME.to_owned()
            } else {
                title.to_owned()
            },
            body: body.to_owned(),
        }
    }
}

/// Shows notifications (blocking; called on a background thread).
pub trait Notifier: Send + Sync + 'static {
    fn deliver(&self, notification: &Notification) -> Result<(), String>;
}

/// Which notifier [`init`] picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Post through macOS.
    Native,
    /// Log only: background mode.
    Background,
    /// Log only: not running from an `.app` bundle.
    NoBundle,
}

/// [`init`]'s choice: never on screen in background mode, never without a
/// bundle identifier.
pub fn delivery(background: bool, in_bundle: bool) -> Delivery {
    if background {
        Delivery::Background
    } else if !in_bundle {
        Delivery::NoBundle
    } else {
        Delivery::Native
    }
}

/// Logs instead of showing.
#[derive(Debug)]
struct LogOnly(Delivery);

impl Notifier for LogOnly {
    fn deliver(&self, n: &Notification) -> Result<(), String> {
        tracing::info!(
            title = %n.title,
            body = %n.body,
            why = ?self.0,
            "native notification not shown"
        );
        Ok(())
    }
}

/// `NSUserNotificationCenter`, posting as [`crate::bundle::BUNDLE_ID`].
#[cfg(target_os = "macos")]
#[derive(Debug)]
struct MacNotifier {
    bundle_id: &'static str,
}

#[cfg(target_os = "macos")]
impl Notifier for MacNotifier {
    fn deliver(&self, n: &Notification) -> Result<(), String> {
        use std::sync::OnceLock;
        // Must run before the first notification: without it the crate
        // looks a bundle id up with AppleScript. Once per process.
        static APPLICATION: OnceLock<Result<(), String>> = OnceLock::new();
        APPLICATION
            .get_or_init(|| {
                mac_notification_sys::set_application(self.bundle_id).map_err(|e| e.to_string())
            })
            .clone()?;
        mac_notification_sys::Notification::new()
            .title(&n.title)
            .message(&n.body)
            .asynchronous(true)
            .send()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

struct GlobalNotifier(Arc<dyn Notifier>);

impl Global for GlobalNotifier {}

/// Picks the notifier ([`delivery`]: background mode and bundle) and keeps
/// it app-wide. Call once at launch, after background mode is known.
pub fn init(cx: &mut App) {
    let how = delivery(
        crate::app::background(),
        crate::bundle::bundle_path().is_some(),
    );
    tracing::debug!(?how, "native notifications");
    let notifier: Arc<dyn Notifier> = match how {
        #[cfg(target_os = "macos")]
        Delivery::Native => Arc::new(MacNotifier {
            bundle_id: crate::bundle::BUNDLE_ID,
        }),
        other => Arc::new(LogOnly(other)),
    };
    cx.set_global(GlobalNotifier(notifier));
}

/// Replaces the notifier (tests).
pub fn set_notifier(notifier: Arc<dyn Notifier>, cx: &mut App) {
    cx.set_global(GlobalNotifier(notifier));
}

/// Shows a native notification (`UiEvent::Notify`). Delivered on a
/// background thread; failures are logged. Before [`init`]: logged only.
pub fn show(title: &str, body: &str, cx: &mut App) {
    let notification = Notification::new(title, body);
    let Some(notifier) = cx.try_global::<GlobalNotifier>().map(|g| g.0.clone()) else {
        tracing::warn!(title = %notification.title, "notifications not initialised; dropped");
        return;
    };
    cx.background_spawn(async move {
        if let Err(e) = notifier.deliver(&notification) {
            tracing::warn!(error = %e, "notification failed");
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use gpui::TestAppContext;

    use super::*;

    #[derive(Default)]
    struct Recording(Mutex<Vec<Notification>>);

    impl Notifier for Recording {
        fn deliver(&self, n: &Notification) -> Result<(), String> {
            self.0.lock().unwrap().push(n.clone());
            Ok(())
        }
    }

    #[test]
    fn shows_only_from_a_bundle_and_never_in_background_mode() {
        assert_eq!(delivery(false, true), Delivery::Native);
        assert_eq!(delivery(false, false), Delivery::NoBundle);
        assert_eq!(delivery(true, true), Delivery::Background);
        assert_eq!(delivery(true, false), Delivery::Background);
    }

    #[test]
    fn an_empty_title_falls_back_to_the_app_name() {
        assert_eq!(
            Notification::new("  ", "Agent finished"),
            Notification {
                title: "Civet".into(),
                body: "Agent finished".into()
            }
        );
        assert_eq!(Notification::new(" fix-login ", "b").title, "fix-login");
    }

    #[gpui::test]
    fn show_delivers_on_a_background_thread(cx: &mut TestAppContext) {
        let rec = Arc::new(Recording::default());
        cx.update(|cx| {
            // Before init: dropped, no panic.
            show("early", "x", cx);
            set_notifier(rec.clone(), cx);
            show("fix-login", "Agent needs input", cx);
        });
        cx.run_until_parked();
        assert_eq!(
            *rec.0.lock().unwrap(),
            vec![Notification::new("fix-login", "Agent needs input")]
        );
    }

    #[gpui::test]
    fn init_never_posts_from_a_test_binary(cx: &mut TestAppContext) {
        // The test binary is not in a bundle: init picks the log-only
        // notifier, so this shows nothing on screen.
        cx.update(|cx| {
            init(cx);
            show("title", "body", cx);
        });
        cx.run_until_parked();
    }
}

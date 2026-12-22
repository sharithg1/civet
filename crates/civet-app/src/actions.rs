//! Every app-level action. The terminal's own (Copy, Paste, SelectAll,
//! ClearScrollback) live in `terminal::view`.
//!
//! Global shortcuts (App.tsx `useShortcuts`) are bound in the `Workspace`
//! key context (the root view) by `keymap`, and handled by
//! `views::root::RootView`.

use gpui::actions;

actions!(
    civet,
    [
        Quit,
        /// ⇧⌘V: paste the clipboard as a file in the worktree (Edit menu).
        PasteAsFile,
        /// App menu "About Civet".
        About,
        /// App menu "Check for Updates…".
        CheckForUpdates,
        /// ⌘, : Settings (toggles).
        OpenSettings,
        /// ⇧⌘T: the colour theme picker (VS Code's "Color Theme"; app menu
        /// "Color Theme…").
        OpenColorTheme,
        /// ⌘K / ⌘P: the worktree switcher (toggles).
        ToggleSwitcher,
        /// ⇧⌘B: send a prompt to agents.
        SendPrompt,
        /// ⌘O: Add project.
        AddProject,
        /// ⌘T: a terminal tab in the active worktree.
        NewTerminal,
        /// ⇧⌘O: a browser tab in the active worktree (`views::browser`;
        /// `$CIVET_BROWSER_URL`, else localhost:3000).
        NewBrowserTab,
        /// ⌘D: split the focused pane to the right.
        SplitRight,
        /// ⇧⌘D: split the focused pane down.
        SplitDown,
        /// ⌘W: close the focused pane or the file tab.
        CloseFocused,
        /// ⌥` : the previously selected worktree.
        PreviousWorktree,
        /// ⌥↓: the next worktree in the sidebar.
        NextWorktreeInList,
        /// ⌥↑: the previous worktree in the sidebar.
        PrevWorktreeInList,
        /// ⌥B: the sidebar.
        ToggleSidebar,
        /// ⌥E: the right panel.
        ToggleRightPanel,
        /// ⌥N: New worktree in the active project.
        NewWorktree,
        /// The keys to the pane in front (its thread or tab was clicked while
        /// the composer had them). Not bound to a key.
        FocusPane,
        /// ⇧⌘N (threads view): the new-thread composer on Ask, a question
        /// about the current project for a read-only agent.
        QuickAsk,
        /// ⌥R (threads view): run the thread's servers, or switch them to
        /// it; else show or hide their panel.
        RunServers,
        /// ⌥T: a terminal tab (connected only).
        OptionTerminal,
        /// ⌥C: a Claude Code tab.
        NewClaudeTab,
        /// ⌥X: a Codex tab.
        NewCodexTab,
        /// Escape: closes the topmost overlay (switcher, settings).
        Dismiss,
        /// ⌘F in Settings: the search field.
        FocusSettingsSearch,
        /// ⌘S in a file tab: save the edited file to the host.
        SaveFile,
        /// ⌘L in a browser tab: the URL bar, its text selected.
        BrowserFocusUrl,
        /// ⌘R in a browser tab: reload the page (or retry a failed load).
        BrowserReload,
        /// ⌘[ in a browser tab: back.
        BrowserBack,
        /// ⌘] in a browser tab: forward.
        BrowserForward,
    ]
);

/// ⌥1…⌥9: the n-th tab (0-based) of the active worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, gpui::Action)]
#[action(namespace = civet, no_json)]
pub struct ActivateTab(pub usize);

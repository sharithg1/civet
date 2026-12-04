//! App-wide actions (namespace `civet`). The terminal's own actions are in
//! [`crate::terminal::view`] (namespace `terminal`). Bindings: [`crate::keymap`].

use gpui::actions;

actions!(
    civet,
    [
        /// ⌘Q: quit.
        Quit,
        /// Edit → Paste as File (⇧⌘V): the clipboard text saved as a file on
        /// the focused pane's host, its path typed into the pane
        /// (paste-as-file.ts). Handled by the terminal.
        PasteAsFile,
    ]
);

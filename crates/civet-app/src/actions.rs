//! App-wide actions (namespace `civet`). The terminal's own actions are in
//! [`crate::terminal::view`] (namespace `terminal`). Bindings: [`crate::keymap`].

use gpui::actions;

actions!(
    civet,
    [
        /// ⌘Q: quit.
        Quit,
    ]
);

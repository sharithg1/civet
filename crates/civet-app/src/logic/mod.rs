//! Pure logic: the ports of `ui/src/lib/*.ts` and `ui/src/layout`, unit
//! tested next to their code. No GPUI state, no I/O.

pub mod agent_status;
pub mod attachments;
pub mod branch_name;
pub mod browser;
pub mod change_selection;
pub mod chat;
pub mod diff;
pub mod file_drop;
pub mod folder_complete;
pub mod fuzzy;
pub mod highlight;
pub mod markdown;
pub mod pane_tree;
pub mod project_picker;
pub mod prompts;
pub mod reorder;
pub mod servers;
pub mod shell_words;
pub mod stats;
pub mod switcher;
pub mod terminal_paths;
pub mod threads;
pub mod usage;
pub mod working_set;
pub mod worktree_view;

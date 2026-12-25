//! Agent chats (docs/CHAT.md): conversations with an agent that runs
//! headless, kept as a log clients read.

mod claude;
mod conversation;
mod log;

pub(crate) use conversation::title_from;

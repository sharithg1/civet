//! Agent chats (docs/CHAT.md) without GPUI: the transcript a client holds
//! ([`Transcript`]), the rows it is drawn as ([`build_rows`]), the code and
//! diffs under a tool call ([`Body`]), words for what the agent does
//! ([`words`]) and the composer's completions ([`compose`]).

pub mod body;
pub mod compose;
pub mod rows;
mod transcript;
pub mod words;

pub use body::{Body, Line, LineKind};
pub use rows::{Fold, Row, RowInput, RowKind, build_rows};
pub use transcript::{Applied, Mismatch, Transcript};

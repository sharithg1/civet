//! A chat on disk: `<state>/chats/<pane>/meta.json` (what it is and how it
//! stands) and `log.jsonl` (its items; the last line of an item counts).
//! Losing the end of either in a crash loses only the end of the chat.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use civet_proto::{AgentStatus, ChatCatalog, ChatItem, ChatState, CommandSpec, PaneId, WorktreeId};
use serde::{Deserialize, Serialize};

use super::claude::Model;
use super::conversation::Todo;

/// Under the state directory.
pub(crate) const CHATS_DIR: &str = "chats";
const META: &str = "meta.json";
const LOG: &str = "log.jsonl";
/// Superseded lines tolerated before the log is rewritten.
const SLACK_LINES: usize = 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Meta {
    pub(crate) created_at_ms: u64,
    pub(crate) title: String,
    /// The title is the user's or the first message's, not a stand-in.
    pub(crate) titled: bool,
    /// It is the session's name, or was given: messages don't change it.
    #[serde(default)]
    pub(crate) named: bool,
    pub(crate) worktree: Option<WorktreeId>,
    pub(crate) cwd: String,
    pub(crate) command: CommandSpec,
    pub(crate) env: Vec<(String, String)>,
    /// The agent has the session: it is resumed, not begun.
    pub(crate) established: bool,
    /// The user's choice.
    pub(crate) model: Option<String>,
    pub(crate) status: AgentStatus,
    pub(crate) state: ChatState,
    pub(crate) catalog: ChatCatalog,
    #[serde(default)]
    pub(crate) models: Vec<Model>,
    #[serde(default)]
    pub(crate) todos: Vec<Todo>,
}

#[derive(Serialize, Deserialize)]
enum Line {
    #[serde(rename = "i")]
    Item(Box<ChatItem>),
    /// Removed.
    #[serde(rename = "r")]
    Removed(u64),
}

/// See the module docs.
#[derive(Debug)]
pub(crate) struct Store {
    dir: PathBuf,
    /// None: opened with the next write.
    log: Option<File>,
    lines: usize,
    /// A write to the log failed, maybe halfway: it is written anew.
    broken: bool,
    /// What `meta.json` holds.
    meta: Vec<u8>,
}

fn private_file(path: &Path, append: bool) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .mode(0o600)
        .open(path)
}

/// Replace `path` in one step.
fn replace(
    path: &Path,
    write: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = private_file(&tmp, false)?;
    write(&mut f)?;
    std::fs::rename(&tmp, path)
}

impl Store {
    pub(crate) fn create(state_dir: &Path, id: PaneId) -> std::io::Result<Self> {
        let dir = state_dir.join(CHATS_DIR).join(id.0.to_string());
        // Left by a chat of this id that could not be read.
        let _ = std::fs::remove_dir_all(&dir);
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        Ok(Self {
            dir,
            log: None,
            lines: 0,
            broken: false,
            meta: Vec::new(),
        })
    }

    /// Ids of the chats on disk, also unreadable ones.
    pub(crate) fn ids(state_dir: &Path) -> Vec<PaneId> {
        std::fs::read_dir(state_dir.join(CHATS_DIR))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok().map(PaneId))
            .collect()
    }

    pub(crate) fn load(
        state_dir: &Path,
        id: PaneId,
    ) -> std::io::Result<(Self, Meta, Vec<ChatItem>)> {
        let dir = state_dir.join(CHATS_DIR).join(id.0.to_string());
        let data = std::fs::read(dir.join(META))?;
        let meta: Meta = serde_json::from_slice(&data)?;
        let mut items = BTreeMap::new();
        let mut lines = 0;
        let mut damaged = false;
        match File::open(dir.join(LOG)) {
            Ok(f) => {
                let mut f = BufReader::new(f);
                let mut line = Vec::new();
                while f.read_until(b'\n', &mut line)? > 0 {
                    lines += 1;
                    match serde_json::from_slice(&line) {
                        Ok(Line::Item(i)) => {
                            items.insert(i.id, *i);
                        }
                        Ok(Line::Removed(id)) => {
                            items.remove(&id);
                        }
                        Err(_) => damaged = true,
                    }
                    // What is appended next must not end up on this line.
                    damaged |= !line.ends_with(b"\n");
                    line.clear();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let items: Vec<ChatItem> = items.into_values().collect();
        let mut store = Self {
            dir,
            log: None,
            lines,
            broken: false,
            meta: data,
        };
        if damaged {
            tracing::warn!(pane = id.0, "part of a chat's history was unreadable");
            store.rewrite(items.iter())?;
        }
        Ok((store, meta, items))
    }

    /// Write what changed; `all` are the chat's items now. After an error
    /// `changed` has to come again.
    pub(crate) fn save<'a>(
        &mut self,
        meta: &Meta,
        changed: &[(u64, Option<ChatItem>)],
        all: impl ExactSizeIterator<Item = &'a ChatItem>,
    ) -> std::io::Result<()> {
        if self.broken || self.lines + changed.len() > 2 * all.len() + SLACK_LINES {
            self.rewrite(all)?;
        } else if !changed.is_empty() {
            let mut out = Vec::new();
            for (id, item) in changed {
                let line = match item {
                    Some(i) => Line::Item(Box::new(i.clone())),
                    None => Line::Removed(*id),
                };
                serde_json::to_writer(&mut out, &line)?;
                out.push(b'\n');
            }
            let log = match &mut self.log {
                Some(f) => f,
                None => self.log.insert(private_file(&self.dir.join(LOG), true)?),
            };
            self.broken = true;
            log.write_all(&out)?;
            self.broken = false;
            self.lines += changed.len();
        }
        let data = serde_json::to_vec(meta)?;
        if data != self.meta {
            replace(&self.dir.join(META), |f| f.write_all(&data))?;
            self.meta = data;
        }
        Ok(())
    }

    fn rewrite<'a>(&mut self, items: impl Iterator<Item = &'a ChatItem>) -> std::io::Result<()> {
        let mut lines = 0;
        self.log = None;
        replace(&self.dir.join(LOG), |f| {
            let mut w = std::io::BufWriter::new(f);
            for i in items {
                serde_json::to_writer(&mut w, &Line::Item(Box::new(i.clone())))?;
                w.write_all(b"\n")?;
                lines += 1;
            }
            w.flush()
        })?;
        self.lines = lines;
        self.broken = false;
        Ok(())
    }

    /// Delete the chat's files.
    pub(crate) fn delete(&mut self) {
        self.log = None;
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            tracing::warn!("deleting {}: {e}", self.dir.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use civet_proto::ChatBody;

    use super::*;

    fn item(id: u64, text: &str) -> ChatItem {
        ChatItem {
            id,
            parent: None,
            at_ms: 0,
            body: ChatBody::Text {
                text: text.into(),
                streaming: false,
            },
        }
    }

    fn meta() -> Meta {
        Meta {
            created_at_ms: 5,
            title: "t".into(),
            titled: true,
            named: false,
            worktree: None,
            cwd: "/".into(),
            command: CommandSpec {
                program: "claude".into(),
                args: vec![],
            },
            env: vec![],
            established: false,
            model: None,
            status: AgentStatus::Idle,
            state: ChatState::default(),
            catalog: ChatCatalog::default(),
            models: vec![],
            todos: vec![],
        }
    }

    #[test]
    fn keeps_a_chat_and_survives_damage() {
        let dir = tempfile::tempdir().unwrap();
        let id = PaneId(7);
        let mut s = Store::create(dir.path(), id).unwrap();
        let mut all = vec![item(1, "a"), item(2, "b"), item(3, "c")];
        let changed = |i: &ChatItem| (i.id, Some(i.clone()));
        s.save(
            &meta(),
            &all.iter().map(changed).collect::<Vec<_>>(),
            all.iter(),
        )
        .unwrap();
        all[1] = item(2, "b2");
        let gone = all.remove(0).id;
        s.save(&meta(), &[(gone, None), changed(&all[0])], all.iter())
            .unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let chat = dir.path().join("chats/7");
        assert_eq!(mode(&chat), 0o700);
        assert_eq!(mode(&chat.join(META)), 0o600);
        assert_eq!(mode(&chat.join(LOG)), 0o600);
        let (_, m, items) = Store::load(dir.path(), id).unwrap();
        assert_eq!((m, &items), (meta(), &all));

        // A line cut off, and one of nonsense.
        let mut f = OpenOptions::new()
            .append(true)
            .open(chat.join(LOG))
            .unwrap();
        f.write_all(b"nonsense\n{\"i\":{\"id\":9").unwrap();
        let (mut s, _, items) = Store::load(dir.path(), id).unwrap();
        assert_eq!(items, all);
        all.push(item(4, "d"));
        s.save(&meta(), &[changed(&all[2])], all.iter()).unwrap();
        assert_eq!(Store::load(dir.path(), id).unwrap().2, all);

        // Many changes to few items don't pile up.
        for i in 0..3000 {
            all[0] = item(2, &i.to_string());
            s.save(&meta(), &[changed(&all[0])], all.iter()).unwrap();
        }
        assert!(s.lines <= SLACK_LINES + 7);
        assert_eq!(Store::load(dir.path(), id).unwrap().2, all);

        // A write that fails halfway: the next one mends the log.
        OpenOptions::new()
            .append(true)
            .open(chat.join(LOG))
            .unwrap()
            .write_all(b"{\"i\":{")
            .unwrap();
        s.log = Some(File::open(chat.join(LOG)).unwrap());
        all.push(item(5, "e"));
        let last = [changed(all.last().unwrap())];
        assert!(s.save(&meta(), &last, all.iter()).is_err(), "read-only");
        s.save(&meta(), &last, all.iter()).unwrap();
        let log = std::fs::read_to_string(chat.join(LOG)).unwrap();
        assert_eq!(log.lines().count(), all.len());
        assert_eq!(Store::load(dir.path(), id).unwrap().2, all);

        assert_eq!(Store::ids(dir.path()), [id]);
        std::fs::write(chat.join(META), b"{").unwrap();
        assert!(Store::load(dir.path(), id).is_err());
        s.delete();
        assert!(Store::ids(dir.path()).is_empty());
    }
}

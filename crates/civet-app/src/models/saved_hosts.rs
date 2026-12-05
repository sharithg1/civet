//! [`SavedHosts`]: state/saved-hosts.ts. The hosts the user connected to,
//! reconnected at the next launch instead of showing the connect screen.
//! Added on a successful connect, removed on disconnect; a failed
//! launch-time reconnect keeps the entry. Kept in `<state>/desktop/hosts.json`
//! as the TS `SavedHost[]` (`civet.hosts.v1`, imported once).

use std::path::{Path, PathBuf};

use civet_client::events::{HostTarget, TransportChoice};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::prefs::write_file_atomic;

/// The saved hosts file in the desktop dir.
pub const HOSTS_FILE: &str = "hosts.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedHost {
    pub host_id: String,
    pub target: HostTarget,
    #[serde(default)]
    pub transport: TransportChoice,
}

/// Parses a saved list; entries without `hostId` / `target` (or that don't
/// parse) are dropped, anything but an array is empty.
pub fn parse_saved_hosts(raw: &str) -> Vec<SavedHost> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(list)) => list
            .into_iter()
            .filter_map(|v| serde_json::from_value::<SavedHost>(v).ok())
            .filter(|h| !h.host_id.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// The saved hosts entity (plain data; changes are written at once).
#[derive(Debug, Default)]
pub struct SavedHosts {
    list: Vec<SavedHost>,
    /// None: in memory only (tests).
    dir: Option<PathBuf>,
}

impl SavedHosts {
    /// Loads `<dir>/hosts.json`.
    pub fn load(dir: &Path) -> Self {
        let list = std::fs::read_to_string(dir.join(HOSTS_FILE))
            .map(|raw| parse_saved_hosts(&raw))
            .unwrap_or_default();
        Self {
            list,
            dir: Some(dir.to_owned()),
        }
    }

    pub fn in_memory(list: Vec<SavedHost>) -> Self {
        Self { list, dir: None }
    }

    /// `loadSavedHosts`.
    pub fn list(&self) -> &[SavedHost] {
        &self.list
    }

    /// `savedHost`.
    pub fn get(&self, host_id: &str) -> Option<&SavedHost> {
        self.list.iter().find(|h| h.host_id == host_id)
    }

    /// `saveHost`: replaces the entry of the same host, at the end.
    pub fn save(&mut self, entry: SavedHost) {
        self.list.retain(|h| h.host_id != entry.host_id);
        self.list.push(entry);
        self.store();
    }

    /// `forgetHost`.
    pub fn forget(&mut self, host_id: &str) {
        self.list.retain(|h| h.host_id != host_id);
        self.store();
    }

    fn store(&self) {
        let Some(dir) = &self.dir else { return };
        let json = serde_json::to_string(&self.list).unwrap_or_else(|_| "[]".into());
        if let Err(e) = write_file_atomic(dir, HOSTS_FILE, &json) {
            tracing::warn!(dir = %dir.display(), error = %e, "saving hosts.json");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_ts_format_and_drops_bad_entries() {
        let raw = r#"[
            {"hostId":"devbox","target":{"kind":"ssh","destination":"devbox","port":2222,"extraArgs":["-A"]},"transport":"ssh"},
            {"hostId":"local","target":{"kind":"local"},"transport":"auto"},
            {"target":{"kind":"local"}},
            {"hostId":"x"},
            7
        ]"#;
        let list = parse_saved_hosts(raw);
        assert_eq!(list.len(), 2);
        assert_eq!(
            list[0].target,
            HostTarget::Ssh {
                destination: "devbox".into(),
                port: Some(2222),
                extra_args: vec!["-A".into()],
            }
        );
        assert_eq!(list[0].transport, TransportChoice::Ssh);
        assert_eq!(list[1].target, HostTarget::Local);
        assert!(parse_saved_hosts("{}").is_empty());
        assert!(parse_saved_hosts("nope").is_empty());
    }

    #[test]
    fn saves_replaces_and_forgets() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = SavedHosts::load(dir.path());
        assert!(s.list().is_empty());
        let local = SavedHost {
            host_id: "local".into(),
            target: HostTarget::Local,
            transport: TransportChoice::Auto,
        };
        s.save(local.clone());
        s.save(SavedHost {
            host_id: "b".into(),
            target: HostTarget::Ssh {
                destination: "b".into(),
                port: None,
                extra_args: vec![],
            },
            transport: TransportChoice::Auto,
        });
        s.save(local.clone());
        let ids: Vec<_> = SavedHosts::load(dir.path())
            .list()
            .iter()
            .map(|h| h.host_id.clone())
            .collect();
        assert_eq!(ids, ["b", "local"]);
        s.forget("b");
        assert_eq!(SavedHosts::load(dir.path()).list(), [local]);
    }
}

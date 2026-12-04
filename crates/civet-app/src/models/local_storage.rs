//! The one-time import of the Tauri app's WebView localStorage
//! (docs/GPUI-PORT.md "Persisted data"), Boa's reader adapted to Civet.
//!
//! WKWebView keeps it in SQLite at
//! `<webkit>/<app>/WebsiteData/Default/<salt>/<salt>/LocalStorage/localstorage.sqlite3`
//! (`ItemTable(key TEXT, value BLOB)`, values UTF-16LE, mostly in the
//! `-wal`). `<webkit>` is `~/Library/WebKit` unless [`WEBKIT_DIR_ENV`] is set
//! (dev runs and tests point it at a scratch copy; never read the real one
//! from a dev run). `<app>` is `dev.civet.desktop` for release builds and
//! `civet-desktop` (the `tauri dev` binary name) for debug builds, matching
//! the state dir each uses.
//!
//! [`import_once`] copies `civet.prefs.v1` → `prefs.json` and
//! `civet.hosts.v1` → `hosts.json` in the desktop dir, each only when the
//! file doesn't exist yet, reading a copy of the database (the original is
//! never opened), then leaves [`IMPORT_MARKER`]. It never fails.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use super::prefs::{PREFS_FILE, write_file_atomic};
use super::saved_hosts::HOSTS_FILE;

/// Overrides the WebKit data dir (`~/Library/WebKit`).
pub const WEBKIT_DIR_ENV: &str = "CIVET_WEBKIT_DIR";

/// Written into the desktop dir once the import ran, whatever it found.
pub const IMPORT_MARKER: &str = ".localstorage-imported";

/// The localStorage keys imported, their file and whether the value must be
/// a JSON object (prefs) or array (hosts).
const IMPORTS: [(&str, &str, Shape); 2] = [
    ("civet.prefs.v1", PREFS_FILE, Shape::Object),
    ("civet.hosts.v1", HOSTS_FILE, Shape::Array),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Object,
    Array,
}

/// The WebKit dir of this build's Tauri app: `$CIVET_WEBKIT_DIR/<app>`, else
/// `~/Library/WebKit/<app>`.
pub fn webkit_app_dir() -> Option<PathBuf> {
    let base = std::env::var_os(WEBKIT_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/WebKit")))?;
    let app = if cfg!(debug_assertions) {
        "civet-desktop"
    } else {
        "dev.civet.desktop"
    };
    Some(base.join(app))
}

/// The localStorage database under an app's WebKit dir (the most recently
/// modified one when WebKit left several salts).
pub fn find_local_storage_db(app_dir: &Path) -> Option<PathBuf> {
    let root = app_dir.join("WebsiteData/Default");
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for outer in std::fs::read_dir(&root).ok()?.flatten() {
        let Ok(inner) = std::fs::read_dir(outer.path()) else {
            continue;
        };
        for inner in inner.flatten() {
            let db = inner.path().join("LocalStorage/localstorage.sqlite3");
            if let Ok(meta) = std::fs::metadata(&db)
                && meta.is_file()
            {
                found.push((meta.modified().unwrap_or(std::time::UNIX_EPOCH), db));
            }
        }
    }
    found
        .into_iter()
        .max_by_key(|(at, _)| *at)
        .map(|(_, db)| db)
}

/// A localStorage value: UTF-16LE in a BLOB (WebKit), or plain TEXT.
fn decode(v: rusqlite::types::ValueRef<'_>) -> Option<String> {
    use rusqlite::types::ValueRef;
    match v {
        ValueRef::Blob(b) if b.len().is_multiple_of(2) => {
            let units: Vec<u16> = b
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16(&units).ok()
        }
        ValueRef::Text(t) => std::str::from_utf8(t).ok().map(str::to_owned),
        _ => None,
    }
}

/// Every key / value of `db`, read from a copy (with its `-wal` / `-shm`)
/// in a temp dir.
pub fn read_items(db: &Path) -> Result<HashMap<String, String>, String> {
    let tmp = tempdir().map_err(|e| e.to_string())?;
    let copy = tmp.path().join("localstorage.sqlite3");
    std::fs::copy(db, &copy).map_err(|e| e.to_string())?;
    for suffix in ["-wal", "-shm"] {
        let mut side = db.as_os_str().to_owned();
        side.push(suffix);
        let side = PathBuf::from(side);
        if side.is_file() {
            let mut dest = copy.as_os_str().to_owned();
            dest.push(suffix);
            std::fs::copy(&side, PathBuf::from(dest)).map_err(|e| e.to_string())?;
        }
    }
    let read = || -> rusqlite::Result<HashMap<String, String>> {
        let conn = rusqlite::Connection::open_with_flags(
            &copy,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let mut items = HashMap::new();
        let mut stmt = conn.prepare("select key, value from ItemTable")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let Ok(key) = row.get::<_, String>(0) else {
                continue;
            };
            if let Some(value) = row.get_ref(1).ok().and_then(decode) {
                items.insert(key, value);
            }
        }
        Ok(items)
    };
    read().map_err(|e| format!("SQLite: {e}"))
}

/// A temp dir removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tempdir() -> io::Result<TempDir> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "civet-localstorage.{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir)?;
    Ok(TempDir(dir))
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub source: Option<PathBuf>,
    pub imported: Vec<&'static str>,
    pub skipped: Vec<(&'static str, String)>,
}

/// Imports the values whose file is missing in `desktop_dir` from the
/// localStorage under `app_dir`.
pub fn import_if_needed(desktop_dir: &Path, app_dir: Option<&Path>) -> ImportReport {
    let mut report = ImportReport::default();
    let mut wanted = Vec::new();
    for (key, file, shape) in IMPORTS {
        match desktop_dir.join(file).try_exists() {
            Ok(false) => wanted.push((key, file, shape)),
            Ok(true) => report.skipped.push((file, "exists".into())),
            Err(e) => report.skipped.push((file, format!("cannot check: {e}"))),
        }
    }
    if wanted.is_empty() {
        return report;
    }
    let skip_all = |report: &mut ImportReport, why: &str| {
        for (_, file, _) in &wanted {
            report.skipped.push((file, why.to_owned()));
        }
    };
    let Some(db) = app_dir.and_then(find_local_storage_db) else {
        skip_all(&mut report, "no localStorage");
        return report;
    };
    report.source = Some(db.clone());
    let items = match read_items(&db) {
        Ok(items) => items,
        Err(e) => {
            tracing::warn!("localStorage import: cannot read {}: {e}", db.display());
            skip_all(&mut report, &format!("cannot read localStorage: {e}"));
            return report;
        }
    };
    for (key, file, shape) in wanted {
        let Some(value) = items.get(key) else {
            report.skipped.push((file, "not in localStorage".into()));
            continue;
        };
        let ok = match serde_json::from_str::<serde_json::Value>(value) {
            Ok(serde_json::Value::Object(_)) => shape == Shape::Object,
            Ok(serde_json::Value::Array(_)) => shape == Shape::Array,
            _ => false,
        };
        if !ok {
            report.skipped.push((file, "not the expected JSON".into()));
            continue;
        }
        match write_file_atomic(desktop_dir, file, value) {
            Ok(()) => report.imported.push(file),
            Err(e) => report.skipped.push((file, format!("cannot write: {e}"))),
        }
    }
    if !report.imported.is_empty() {
        tracing::info!("imported {:?} from localStorage", report.imported);
    }
    report
}

/// The startup import, at most once per desktop dir: None when the marker
/// is there or both files exist (marked then too).
pub fn import_once(desktop_dir: &Path, app_dir: Option<&Path>) -> Option<ImportReport> {
    let marker = desktop_dir.join(IMPORT_MARKER);
    if marker.try_exists().unwrap_or(true) {
        return None;
    }
    let has = |file: &str| desktop_dir.join(file).try_exists().unwrap_or(true);
    let report = if has(PREFS_FILE) && has(HOSTS_FILE) {
        None
    } else {
        Some(import_if_needed(desktop_dir, app_dir))
    };
    let note = serde_json::json!({
        "at": crate::logic::worktree_view::now_ms(),
        "imported": report.as_ref().map(|r| r.imported.clone()).unwrap_or_default(),
    });
    if let Err(e) = write_file_atomic(desktop_dir, IMPORT_MARKER, &note.to_string()) {
        tracing::warn!(
            "localStorage import: cannot write {}: {e}",
            marker.display()
        );
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::types::Value as Sql;

    fn utf16le(s: &str) -> Sql {
        Sql::Blob(s.encode_utf16().flat_map(u16::to_le_bytes).collect())
    }

    /// A fake WebKit app dir with a localStorage db holding `items`, the
    /// rows left in the `-wal`.
    fn fake_app_dir(root: &Path, items: &[(&str, Sql)]) -> PathBuf {
        let app = root.join("WebKit/civet-desktop");
        let ls = app.join("WebsiteData/Default/salty/salty/LocalStorage");
        std::fs::create_dir_all(&ls).unwrap();
        let conn = rusqlite::Connection::open(ls.join("localstorage.sqlite3")).unwrap();
        conn.execute_batch(
            "pragma journal_mode = wal;
             create table ItemTable (key text unique on conflict replace, value blob not null on conflict fail);",
        )
        .unwrap();
        for (k, v) in items {
            conn.execute(
                "insert into ItemTable (key, value) values (?1, ?2)",
                rusqlite::params![k, v],
            )
            .unwrap();
        }
        std::mem::forget(conn);
        app
    }

    const PREFS: &str =
        r#"{"agentCommand":"claude --model opus","sidebarWidth":300,"note":"é – 😀"}"#;
    const HOSTS: &str = r#"[{"hostId":"local","target":{"kind":"local"},"transport":"auto"}]"#;

    #[test]
    fn imports_prefs_and_hosts_once_from_utf16le_values() {
        let root = tempfile::tempdir().unwrap();
        let app = fake_app_dir(
            root.path(),
            &[
                ("civet.prefs.v1", utf16le(PREFS)),
                ("civet.hosts.v1", utf16le(HOSTS)),
                ("odd", Sql::Blob(vec![0x41])),
            ],
        );
        let db = find_local_storage_db(&app).unwrap();
        let before = std::fs::read(&db).unwrap();
        let desktop = root.path().join("state/desktop");
        let r = import_once(&desktop, Some(&app)).unwrap();
        assert_eq!(r.imported, [PREFS_FILE, HOSTS_FILE]);
        assert_eq!(
            std::fs::read_to_string(desktop.join(PREFS_FILE)).unwrap(),
            PREFS
        );
        assert_eq!(
            std::fs::read_to_string(desktop.join(HOSTS_FILE)).unwrap(),
            HOSTS
        );
        assert_eq!(
            std::fs::read(&db).unwrap(),
            before,
            "the original is untouched"
        );
        // What the app makes of them.
        let prefs = crate::models::prefs::PrefValues::from_json(PREFS);
        assert_eq!(prefs.agent_command, "claude --model opus");
        assert_eq!(
            super::super::saved_hosts::SavedHosts::load(&desktop)
                .list()
                .len(),
            1
        );
        // Once: the marker stops a second run even with a file gone.
        std::fs::remove_file(desktop.join(PREFS_FILE)).unwrap();
        assert_eq!(import_once(&desktop, Some(&app)), None);
        assert!(!desktop.join(PREFS_FILE).exists());
    }

    #[test]
    fn never_overwrites_and_skips_bad_values() {
        let root = tempfile::tempdir().unwrap();
        let app = fake_app_dir(
            root.path(),
            &[
                ("civet.prefs.v1", utf16le("[1]")),
                ("civet.hosts.v1", utf16le(HOSTS)),
            ],
        );
        let desktop = root.path().join("desktop");
        std::fs::create_dir_all(&desktop).unwrap();
        std::fs::write(desktop.join(HOSTS_FILE), "[]").unwrap();
        let r = import_if_needed(&desktop, Some(&app));
        assert!(r.imported.is_empty());
        assert_eq!(
            r.skipped,
            [
                (HOSTS_FILE, "exists".to_owned()),
                (PREFS_FILE, "not the expected JSON".to_owned()),
            ]
        );
        assert_eq!(
            std::fs::read_to_string(desktop.join(HOSTS_FILE)).unwrap(),
            "[]"
        );
    }

    #[test]
    fn without_local_storage_marks_and_never_fails() {
        let root = tempfile::tempdir().unwrap();
        let desktop = root.path().join("desktop");
        let r = import_once(&desktop, Some(&root.path().join("nowhere"))).unwrap();
        assert!(r.imported.is_empty());
        assert!(desktop.join(IMPORT_MARKER).exists());
        assert_eq!(import_once(&desktop, None), None);

        // A broken database.
        let other = root.path().join("d2");
        let ls = root.path().join("bad/WebsiteData/Default/s/s/LocalStorage");
        std::fs::create_dir_all(&ls).unwrap();
        std::fs::write(ls.join("localstorage.sqlite3"), "not a database at all").unwrap();
        let r = import_if_needed(&other, Some(&root.path().join("bad")));
        assert!(r.imported.is_empty());
        assert!(
            r.skipped[0].1.starts_with("cannot read localStorage"),
            "{:?}",
            r.skipped
        );
    }
}

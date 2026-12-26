//! The logs Claude Code keeps of its sessions
//! (`~/.claude/projects/<checkout>/<session>.jsonl`): where they are, and
//! which belong to a checkout. Shared by agent usage (civetd) and chats.

use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

/// How much of a log's start is looked at for its first message: the lines
/// that begin there.
const HEAD_BYTES: u64 = 512 * 1024;
/// The longest line read there. A message has its images in it.
const MAX_LINE_BYTES: u64 = 32 * 1024 * 1024;
/// How much of its end for its title.
const TAIL_BYTES: u64 = 64 * 1024;
/// Claude cuts longer directory names and adds a hash.
const MAX_SLUG: usize = 200;

/// The projects directory of the daemon's user, honouring
/// `$CLAUDE_CONFIG_DIR`.
pub fn claude_projects_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".claude")))
        .map(|d| d.join("projects"))
}

/// `2026-10-28T03:13:15.682Z` (or with a `+hh:mm` offset) → ms since epoch.
pub fn parse_time_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut i = 19;
    let mut ms = 0i64;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let frac = &s[start..i];
        let digits: String = frac.chars().chain("000".chars()).take(3).collect();
        ms = digits.parse().ok()?;
    }
    let offset_min = match b.get(i) {
        None | Some(b'Z' | b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let oh = num(i + 1..i + 3)?;
            let om = num(i + 4..i + 6)?;
            let m = oh * 60 + om;
            if *sign == b'+' { m } else { -m }
        }
        _ => return None,
    };
    // Days from civil (Howard Hinnant).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset_min * 60;
    u64::try_from(secs * 1000 + ms).ok()
}

/// The session a log belongs to: its name without `.jsonl`.
pub fn jsonl_stem(p: &Path) -> Option<String> {
    (p.extension()? == "jsonl").then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))?
}

/// The log of session `id`.
pub(crate) fn find(root: &Path, id: &str) -> Option<PathBuf> {
    let name = format!("{id}.jsonl");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join(&name))
        .find(|p| p.is_file())
}

/// A session of a checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) updated_ms: u64,
}

/// The sessions that ran in `cwd`, newest first, at most `max`. `prompt`
/// reads the user's message from a line of the log, if it is one.
pub(crate) fn list(
    root: &Path,
    cwd: &Path,
    max: usize,
    prompt: impl Fn(&Value) -> Option<String>,
) -> Vec<Session> {
    // Claude names the directory it runs in without symlinks.
    let mut cwds = vec![cwd.to_path_buf()];
    cwds.extend(cwd.canonicalize().ok().filter(|c| c != cwd));
    let mut found: Vec<(u64, PathBuf, String)> = Vec::new();
    for dir in cwds.iter().flat_map(|c| project_dirs(root, c)) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            let (Some(id), Ok(meta)) = (jsonl_stem(&path), e.metadata()) else {
                continue;
            };
            let updated = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            if meta.is_file() {
                found.push((updated, path, id));
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    found.dedup_by(|a, b| a.2 == b.2);
    found
        .into_iter()
        .filter_map(|(updated_ms, path, id)| {
            let title = title(&path, &cwds, &prompt)?;
            Some(Session {
                id,
                title,
                updated_ms,
            })
        })
        .take(max)
        .collect()
}

/// Claude's directory for `cwd`: its path with everything but letters and
/// digits as `-`.
fn project_dirs(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let slug: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if slug.len() <= MAX_SLUG {
        return vec![root.join(slug)];
    }
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(&slug[..MAX_SLUG])
        })
        .map(|e| e.path())
        .collect()
}

/// What a session is about: the title it was given, else its first message.
/// None: nothing was said, or it ran elsewhere (two paths can share a
/// directory).
fn title(
    path: &Path,
    cwds: &[PathBuf],
    prompt: &impl Fn(&Value) -> Option<String>,
) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut first = None;
    let mut given = None;
    let mut cwd_seen = false;
    let mut line = Vec::new();
    let mut head = BufReader::new(&mut file);
    let mut at = 0;
    let mut too_long = false;
    while at < HEAD_BYTES && !too_long {
        line.clear();
        let read = (&mut head)
            .take(MAX_LINE_BYTES)
            .read_until(b'\n', &mut line);
        let Some(n) = read.ok().filter(|n| *n > 0) else {
            break;
        };
        at += n as u64;
        too_long = n as u64 == MAX_LINE_BYTES;
        let v: Value = serde_json::from_slice(&line).unwrap_or_default();
        if !cwd_seen && let Some(cwd) = v["cwd"].as_str() {
            cwd_seen = true;
            if !cwds.iter().any(|c| c == Path::new(cwd)) {
                return None;
            }
        }
        given = given_title(&v).or(given);
        first = first.or_else(|| prompt(&v));
        if first.is_some() && cwd_seen {
            break;
        }
    }
    // Too long to read, something was said all the same.
    if first.is_none() && !too_long {
        return None;
    }
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail).ok()?;
    for l in tail.split(|b| *b == b'\n') {
        let v: Value = serde_json::from_slice(l).unwrap_or_default();
        given = given_title(&v).or(given);
    }
    crate::chat::title_from(&given.or(first)?)
}

fn given_title(v: &Value) -> Option<String> {
    let key = match v["type"].as_str()? {
        "custom-title" => "customTitle",
        "ai-title" => "aiTitle",
        "summary" => "summary",
        _ => return None,
    };
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: &str = "2026-10-28T03:13:15.682Z";
    const T0_MS: u64 = 1_793_157_195_682;

    #[test]
    fn parses_timestamps() {
        assert_eq!(parse_time_ms(T0), Some(T0_MS));
        assert_eq!(parse_time_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time_ms("2026-10-28T03:13:15Z"), Some(T0_MS - 682));
        assert_eq!(parse_time_ms("2026-10-28T05:13:15.682+02:00"), Some(T0_MS));
        assert_eq!(
            parse_time_ms("2000-02-29T00:00:00.5Z"),
            Some(951_782_400_500)
        );
        assert_eq!(parse_time_ms("yesterday"), None);
    }

    #[test]
    fn lists_the_sessions_of_a_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = Path::new("/no such/repo.x");
        let project = dir.path().join("-no-such-repo-x");
        std::fs::create_dir(&project).unwrap();
        let write = |name: &str, lines: &[Value], age_s: u64| {
            let path = project.join(format!("{name}.jsonl"));
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            std::fs::write(&path, text).unwrap();
            let when = std::time::SystemTime::now() - std::time::Duration::from_secs(age_s);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        };
        let say =
            |cwd: &str, text: &str| serde_json::json!({"type": "user", "cwd": cwd, "say": text});
        let here = cwd.to_str().unwrap();
        write("old", &[say(here, "First\nmore")], 100);
        write(
            "named",
            &[
                say(here, "Something"),
                serde_json::json!({"type": "custom-title", "customTitle": "Its name"}),
            ],
            50,
        );
        write("elsewhere", &[say("/no-such/repo.x", "Other")], 10);
        write("silent", &[serde_json::json!({"type": "mode"})], 10);
        let image = "A".repeat(2 * HEAD_BYTES as usize);
        write(
            "picture",
            &[
                serde_json::json!({"type": "mode"}),
                serde_json::json!({"type": "user", "image": image, "cwd": here,
                    "say": "[Image #1] Like this"}),
            ],
            200,
        );
        let prompt = |v: &Value| v["say"].as_str().map(str::to_owned);
        let got: Vec<_> = list(dir.path(), cwd, 9, prompt)
            .into_iter()
            .map(|s| (s.id, s.title))
            .collect();
        assert_eq!(
            got,
            [
                ("named".to_owned(), "Its name".to_owned()),
                ("old".to_owned(), "First".to_owned()),
                ("picture".to_owned(), "Like this".to_owned())
            ]
        );
        assert_eq!(list(dir.path(), cwd, 1, prompt).len(), 1);
        assert_eq!(find(dir.path(), "old"), Some(project.join("old.jsonl")));
        assert_eq!(find(dir.path(), "gone"), None);
    }
}

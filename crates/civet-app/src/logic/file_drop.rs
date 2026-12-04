//! What a file dropped (or an image pasted) on a pane turns into
//! (terminal/file-drop.ts, ported from Orca, posix only). Image files go in
//! as a *bracketed paste* of the path: that is how terminal TUIs (Claude
//! Code, Codex) recognise an image attachment, the same as a screenshot
//! paste. Other files are typed as shell-escaped paths, like dropping a file
//! on Ghostty or Terminal.app.

use std::time::{SystemTime, UNIX_EPOCH};

/// One piece of input for a drop, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropChunk {
    /// Sent as a paste (bracketed when the program asked for it).
    Paste(String),
    /// Typed as is.
    Type(String),
}

const IMAGE_EXTENSIONS: [&str; 8] = [
    ".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".bmp", ".ico",
];

/// Why (Orca): a space is unsafe raw because Codex shlex-splits a pasted path.
fn raw_paste_unsafe(c: char) -> bool {
    " \"'`$;&|<>(){}[]*?!#\\".contains(c)
}

/// An image file, by the basename's extension.
pub fn is_image_path(path: &str) -> bool {
    let Some(dot) = path.rfind('.') else {
        return false;
    };
    if path.rfind('/').is_some_and(|slash| dot < slash) {
        return false;
    }
    let ext = path[dot..].to_lowercase();
    IMAGE_EXTENSIONS.contains(&ext.as_str())
}

fn has_control_byte(path: &str) -> bool {
    path.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

/// Shell-escape for typed input: bare when safe, else single-quoted.
pub fn shell_escape_path(path: &str) -> String {
    let safe = !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./@:-".contains(c));
    if safe {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

fn can_paste_raw(path: &str) -> bool {
    !has_control_byte(path) && !path.chars().any(raw_paste_unsafe)
}

/// Text to bracketed-paste for an image path, or None when a paste frame
/// would alter it (control bytes). Why backslashes (Orca): Claude Code strips
/// only one outer quote pair, so a `'\''` splice would leak quotes into the
/// path.
fn image_paste_text(path: &str) -> Option<String> {
    if has_control_byte(path) {
        return None;
    }
    if can_paste_raw(path) {
        return Some(path.to_owned());
    }
    let mut out = String::with_capacity(path.len() + 8);
    for c in path.chars() {
        let keep = c.is_ascii_alphanumeric() || "_./@:-".contains(c) || (c as u32) >= 0x80;
        if !keep {
            out.push('\\');
        }
        out.push(c);
    }
    Some(out)
}

/// The input to send, in order, for `paths` dropped on a pane.
pub fn drop_chunks(paths: &[String]) -> Vec<DropChunk> {
    let mut out = Vec::new();
    for (i, path) in paths.iter().enumerate() {
        let paste = if is_image_path(path) {
            image_paste_text(path)
        } else {
            None
        };
        let Some(paste) = paste else {
            out.push(DropChunk::Type(format!("{} ", shell_escape_path(path))));
            continue;
        };
        let raw = paste == *path;
        out.push(DropChunk::Paste(paste));
        // A pasted image carries no trailing space; separate it from what
        // follows unless both are raw image pastes (self-delimiting for TUIs).
        if let Some(next) = paths.get(i + 1)
            && !(raw && is_image_path(next) && can_paste_raw(next))
        {
            out.push(DropChunk::Type(" ".into()));
        }
    }
    out
}

/// `20250102-030405` (UTC) for file names.
fn file_time(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

/// Days since 1970-01-01 → (year, month, day) in the proleptic Gregorian
/// calendar (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// File name for a pasted image of MIME `mime`: `clipboard-<time>.<ext>`.
pub fn clipboard_image_name(mime: &str, now: SystemTime) -> String {
    let sub = mime
        .split('/')
        .nth(1)
        .unwrap_or("png")
        .replace("jpeg", "jpg");
    let ext: String = sub
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect();
    let ext = if ext.is_empty() { "png".into() } else { ext };
    format!("clipboard-{}.{ext}", file_time(now))
}

/// File name for Paste as File (⇧⌘V): `paste-<time>.txt`.
pub fn paste_file_name(now: SystemTime) -> String {
    format!("paste-{}.txt", file_time(now))
}

pub const LARGE_PASTE_LINES: usize = 200;
pub const LARGE_PASTE_CHARS: usize = 20 * 1024;

/// A text paste big enough to suggest Paste as File instead (≈200 lines or
/// ≈20 KB). Characters are counted as UTF-16 units, as the TS does.
pub fn is_large_paste(text: &str) -> bool {
    if text.encode_utf16().count() >= LARGE_PASTE_CHARS {
        return true;
    }
    text.matches('\n').count() + 1 >= LARGE_PASTE_LINES
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn v(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| (*p).to_owned()).collect()
    }

    fn paste(s: &str) -> DropChunk {
        DropChunk::Paste(s.into())
    }

    fn typed(s: &str) -> DropChunk {
        DropChunk::Type(s.into())
    }

    #[test]
    fn recognises_image_files_by_the_basename_extension() {
        assert!(is_image_path("/a/Shot.PNG"));
        assert!(!is_image_path("/home/jane.doe/photo"));
        assert!(!is_image_path("/a/notes.txt"));
    }

    #[test]
    fn pastes_a_safe_image_path_raw() {
        assert_eq!(drop_chunks(&v(&["/tmp/a.png"])), [paste("/tmp/a.png")]);
    }

    #[test]
    fn backslash_escapes_an_image_path_with_spaces() {
        assert_eq!(
            drop_chunks(&v(&["/Users/me/Screen Shot (1).png"])),
            [paste("/Users/me/Screen\\ Shot\\ \\(1\\).png")]
        );
    }

    #[test]
    fn types_other_files_shell_escaped_with_a_trailing_space() {
        assert_eq!(
            drop_chunks(&v(&["/a/b.ts", "/a/it's.md"])),
            [typed("/a/b.ts "), typed("'/a/it'\\''s.md' ")]
        );
        assert_eq!(shell_escape_path("/a b"), "'/a b'");
    }

    #[test]
    fn separates_an_image_paste_from_following_input() {
        assert_eq!(
            drop_chunks(&v(&["/a.png", "/b.png"])),
            [paste("/a.png"), paste("/b.png")]
        );
        assert_eq!(
            drop_chunks(&v(&["/a.png", "/b.ts"])),
            [paste("/a.png"), typed(" "), typed("/b.ts ")]
        );
    }

    #[test]
    fn names_pasted_images_and_paste_files_by_type_and_time() {
        // 2026-10-15T11:02:03.456Z
        let at = UNIX_EPOCH + Duration::from_millis(1_792_062_123_456);
        assert_eq!(
            clipboard_image_name("image/png", at),
            "clipboard-20261015-110203.png"
        );
        assert_eq!(
            clipboard_image_name("image/jpeg", at),
            "clipboard-20261015-110203.jpg"
        );
        assert_eq!(paste_file_name(at), "paste-20261015-110203.txt");
    }

    #[test]
    fn flags_pastes_of_about_200_lines_or_20_kb_as_large() {
        assert!(!is_large_paste(""));
        assert!(!is_large_paste("one line"));
        assert!(!is_large_paste(&"x\n".repeat(198)));
        assert!(is_large_paste(&"x\n".repeat(199)));
        assert!(!is_large_paste(&"x".repeat(LARGE_PASTE_CHARS - 1)));
        assert!(is_large_paste(&"x".repeat(LARGE_PASTE_CHARS)));
    }
}

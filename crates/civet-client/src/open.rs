//! Opening things on this Mac: files an agent named in a pane (in their
//! default app), forwarded ports, pull requests and Markdown links (in the
//! default browser). Every URL is checked before `open` sees it, so nothing
//! the daemon or a document supplies can launch anything else locally.

use std::path::Path;

use crate::error::CmdError;
use crate::hosts::HostManager;

type Res<T> = Result<T, CmdError>;

/// What [`open_host_file`] did.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedFile {
    /// The file on this Mac.
    pub path: String,
    /// It was copied from a remote host (into Downloads) first.
    pub downloaded: bool,
    /// Shown in Finder instead of opened (see [`open_host_file`]).
    pub revealed: bool,
}

/// Open a file an agent named in a pane (`path` absolute, `~/…`, or
/// relative to `cwd`, on the host) in its default app. On This Mac the file
/// is opened where it is; from a remote host it is first copied into
/// `~/Downloads` (never replacing anything).
///
/// `open` runs what it is given, so nothing runnable is opened, only shown
/// in Finder: a local file with an execute bit, and a download that could
/// not be marked as one (`com.apple.quarantine`, which makes macOS ask
/// before running it, like a browser's downloads; they also never carry an
/// execute bit).
pub async fn open_host_file(
    hosts: &HostManager,
    host_id: &str,
    path: String,
    cwd: Option<String>,
) -> Res<OpenedFile> {
    let (local, downloaded, reveal) = if hosts.is_local(host_id)? {
        let file = hosts.stat_host_file(host_id, path, cwd).await?;
        let local = std::path::PathBuf::from(file.path);
        let reveal = is_executable(&local);
        (local, false, reveal)
    } else {
        let dir = dirs::download_dir()
            .ok_or_else(|| CmdError::new("io", "this Mac has no Downloads folder"))?;
        let local = hosts.download_host_file(host_id, path, cwd, &dir).await?;
        let reveal = !quarantine(&local).await;
        (local, true, reveal)
    };
    let mut open = tokio::process::Command::new("/usr/bin/open");
    if reveal {
        open.arg("-R");
    }
    // `--`: a name starting with `-` is not an option.
    let status = open
        .arg("--")
        .arg(&local)
        .status()
        .await
        .map_err(|e| CmdError::new("io", format!("open: {e}")))?;
    if !status.success() {
        return Err(CmdError::new(
            "io",
            format!("open {} failed ({status})", local.display()),
        ));
    }
    Ok(OpenedFile {
        path: local.to_string_lossy().into_owned(),
        downloaded,
        revealed: reveal,
    })
}

/// Any execute bit (unreadable metadata counts: better shown than run).
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).map_or(true, |m| m.permissions().mode() & 0o111 != 0)
}

/// Mark `path` as downloaded (`com.apple.quarantine`), as browsers do.
/// False if that failed.
pub async fn quarantine(path: &Path) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // flags;time;agent;uuid. 0081: downloaded, not yet approved by the user.
    let value = format!("0081;{now:x};Civet;");
    tokio::process::Command::new("/usr/bin/xattr")
        .args(["-w", "com.apple.quarantine", &value, "--"])
        .arg(path)
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Open a forwarded port in the default browser. Only
/// `http(s)://localhost` / `127.0.0.1` URLs: the UI never needs anything
/// else.
pub async fn open_local_url(url: &str) -> Res<()> {
    if !is_local_url(url) {
        return Err(CmdError::new(
            "invalidArgument",
            "only http://localhost URLs can be opened",
        ));
    }
    open_in_browser(url).await
}

/// Open a pull request (sidebar PR icon) in the default browser. Only
/// `https://<host>/<owner>/<repo>/pull/<number>`: the URL comes from `gh`
/// on the host, so it is checked like any other input.
pub async fn open_pull_request(url: &str) -> Res<()> {
    if !is_pull_request_url(url) {
        return Err(CmdError::new("invalidArgument", "not a pull request URL"));
    }
    open_in_browser(url).await
}

/// Open a link clicked in a Markdown preview (or a pane) in the default
/// browser. Only `http(s)://` URLs: never `file://`, app schemes or
/// anything `open` would launch locally.
pub async fn open_web_url(url: &str) -> Res<()> {
    if !is_web_url(url) {
        return Err(CmdError::new(
            "invalidArgument",
            "only http(s) URLs can be opened",
        ));
    }
    open_in_browser(url).await
}

/// `/usr/bin/open <url>`, unchecked: call it with a URL one of the
/// validators below accepted.
pub async fn open_in_browser(url: &str) -> Res<()> {
    let status = tokio::process::Command::new("/usr/bin/open")
        .arg(url)
        .status()
        .await
        .map_err(|e| CmdError::new("io", format!("open: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(CmdError::new("io", format!("open {url} failed ({status})")))
    }
}

/// `https://<host>/<owner>/<repo>/pull/<number>` (github.com or an
/// Enterprise host), nothing after the number but an optional `/`.
pub fn is_pull_request_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let ok_part = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
    matches!(
        parts.as_slice(),
        [host, owner, repo, "pull", number]
            if ok_part(host)
                && ok_part(owner)
                && ok_part(repo)
                && !number.is_empty()
                && number.chars().all(|c| c.is_ascii_digit())
    )
}

/// `http(s)://<host>...` with a non-empty host and no whitespace or control
/// characters.
pub fn is_web_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority.starts_with('-')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// `http(s)://localhost[:port][/...]` or the same with `127.0.0.1`.
pub fn is_local_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    matches!(host, "localhost" | "127.0.0.1")
        && port.is_none_or(|p| !p.is_empty() && p.parse::<u16>().is_ok())
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Strings that carry one byte per char (codes 0–255), as the webview's
/// `onBinary` input does: each char's code as a byte, `?` for anything
/// above 255.
pub fn binary_string_bytes(data: &str) -> Vec<u8> {
    data.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_strings_map_char_codes_to_bytes() {
        assert_eq!(
            binary_string_bytes("\u{0}a\u{ff}\u{80}"),
            vec![0, b'a', 0xff, 0x80]
        );
        assert_eq!(binary_string_bytes("\u{100}"), vec![b'?']);
    }

    #[test]
    fn executables_are_not_opened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        assert!(!is_executable(&file));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o744)).unwrap();
        assert!(is_executable(&file));
        assert!(is_executable(&dir.path().join("missing")));
    }

    /// `xattr` and `com.apple.quarantine` are macOS-only.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn downloads_are_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("-a b.png");
        std::fs::write(&file, "x").unwrap();
        assert!(quarantine(&file).await);
        let out = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine", "--"])
            .arg(&file)
            .output()
            .unwrap();
        let value = String::from_utf8_lossy(&out.stdout);
        assert!(
            value.starts_with("0081;") && value.trim_end().ends_with(";Civet;"),
            "{value}"
        );
        assert!(!quarantine(&dir.path().join("missing")).await);
    }

    #[test]
    fn only_web_urls_open() {
        assert!(is_web_url("https://example.com"));
        assert!(is_web_url("http://example.com/a?b#c"));
        assert!(!is_web_url("https://"));
        assert!(!is_web_url("https:///etc/passwd"));
        assert!(!is_web_url("file:///etc/passwd"));
        assert!(!is_web_url("vscode://file/x"));
        assert!(!is_web_url("https://example.com/a b"));
        assert!(!is_web_url("https://example.com/\n"));
        assert!(!is_web_url("HTTPS://example.com"));
    }

    #[test]
    fn only_local_urls_open() {
        assert!(is_local_url("http://localhost:5173"));
        assert!(is_local_url("http://localhost:5173/a?b#c"));
        assert!(is_local_url("https://127.0.0.1:8443/"));
        assert!(is_local_url("http://localhost"));
        assert!(!is_local_url("http://localhost.evil.com:80"));
        assert!(!is_local_url("http://localhost:/"));
        assert!(!is_local_url("http://localhost:99999"));
        assert!(!is_local_url("http://user@localhost:80"));
        assert!(!is_local_url("file:///etc/passwd"));
        assert!(!is_local_url("http://example.com"));
        assert!(!is_local_url("http://localhost:80/ -a Terminal"));
    }

    #[test]
    fn pull_request_urls() {
        assert!(is_pull_request_url("https://github.com/o/r/pull/5"));
        assert!(is_pull_request_url(
            "https://ghe.corp.example/my-org/my.repo/pull/12/"
        ));
        assert!(!is_pull_request_url("http://github.com/o/r/pull/5"));
        assert!(!is_pull_request_url("https://github.com/o/r/issues/5"));
        assert!(!is_pull_request_url("https://github.com/o/r/pull/5/files"));
        assert!(!is_pull_request_url("https://user@github.com/o/r/pull/5"));
        assert!(!is_pull_request_url("https://github.com/o/r/pull/5?x=1"));
        assert!(!is_pull_request_url("https://github.com/o/r/pull/"));
        assert!(!is_pull_request_url(
            "https://github.com/o/r/pull/5 -a Terminal"
        ));
        assert!(!is_pull_request_url("file:///o/r/pull/5"));
    }
}

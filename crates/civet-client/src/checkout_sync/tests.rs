use super::*;

/// A repository with `src/a.txt` and an ignore file, committed.
async fn repo(dir: &Path) -> String {
    let p = dir.to_str().unwrap().to_owned();
    git_out(&p, &["init", "-q", "-b", "main"]).await.unwrap();
    for (k, v) in [
        ("user.email", "dev@example.invalid"),
        ("user.name", "Dev"),
        ("commit.gpgsign", "false"),
    ] {
        git_out(&p, &["config", k, v]).await.unwrap();
    }
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/a.txt"), "one\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "/target\n*.log\n").unwrap();
    git_out(&p, &["add", "-A"]).await.unwrap();
    git_out(&p, &["commit", "-q", "-m", "one"]).await.unwrap();
    p
}

fn names(files: &[UnsyncedFile]) -> Vec<(&str, &str)> {
    files.iter().map(|f| (f.path.as_str(), f.change)).collect()
}

#[test]
fn urls_name_the_host_and_port() {
    let ssh = |port| SyncSource::Ssh {
        destination: "me@box".into(),
        port,
        path: "/w/a".into(),
    };
    assert_eq!(ssh(None).url(), "me@box:/w/a");
    assert_eq!(ssh(Some(2222)).url(), "me@box:2222:/w/a");
    assert_eq!(SyncSource::Local("/w/a".into()).url(), "/w/a");
}

#[test]
fn ignore_files_become_mutagen_patterns() {
    let text = "# comment\n\n/target\n*.log\nbuild/\ndocs/out\n!keep.log\n";
    assert_eq!(
        gitignore_patterns("", text),
        ["/target", "*.log", "build/", "/docs/out", "!keep.log"]
    );
    assert_eq!(
        gitignore_patterns("web/app", text),
        [
            "/web/app/target",
            "/web/app/**/*.log",
            "/web/app/**/build/",
            "/web/app/docs/out",
            "!/web/app/**/keep.log"
        ]
    );
}

#[test]
fn skips_match_names_anywhere_and_paths_from_the_root() {
    let skip = [
        "node_modules".to_owned(),
        ".env*".into(),
        "/web/dist".into(),
    ];
    for p in [
        "node_modules/x",
        "a/node_modules/x/y",
        ".env.local",
        "web/dist/i.js",
    ] {
        assert!(skipped(p, &skip), "{p}");
    }
    for p in ["src/a", "dist/i.js", "node_modules2/x", "web/distant"] {
        assert!(!skipped(p, &skip), "{p}");
    }
}

#[test]
fn a_session_says_how_it_is() {
    let s = |status: &str, paused| Session {
        status: status.into(),
        paused,
        ..Session::default()
    };
    assert_eq!(s("watching", false).state(), SyncStatus::UpToDate);
    assert_eq!(s("staging-beta", false).state(), SyncStatus::Syncing);
    for (status, paused) in [
        ("disconnected", false),
        ("halted-on-root-emptied", false),
        ("watching", true),
    ] {
        assert!(
            matches!(s(status, paused).state(), SyncStatus::Stopped(_)),
            "{status}"
        );
    }
}

#[tokio::test]
async fn ignored_files_linked_worktrees_and_git_are_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let p = repo(dir.path()).await;
    std::fs::create_dir_all(dir.path().join("target")).unwrap();
    std::fs::write(dir.path().join("target/x"), "x").unwrap();
    std::fs::write(
        dir.path().join(".git/info/exclude"),
        "private[1].txt\nprivate\\[1\\].txt\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("private[1].txt"), "x").unwrap();
    git_out(&p, &["worktree", "add", "-q", "wt/b", "-b", "b"])
        .await
        .unwrap();
    let got = ignore_paths(&p, &[".env".to_owned()]).await.unwrap();
    for want in ["/target", "*.log", "/private\\[1\\].txt", ".env", "/wt/b"] {
        assert!(got.iter().any(|g| g == want), "{want} in {got:?}");
    }
    assert_eq!(got.last().unwrap(), ".git");
    assert!(config_yaml(&got).contains(r#"- "/private\\[1\\].txt""#));
}

#[tokio::test]
async fn only_edits_made_since_the_last_sync_are_unsynced() {
    let dir = tempfile::tempdir().unwrap();
    let trees = tempfile::tempdir().unwrap();
    let p = repo(dir.path()).await;
    let skip = ["node_modules".to_owned()];
    assert!(
        unsynced(&p, None, trees.path(), &skip)
            .await
            .unwrap()
            .is_empty()
    );

    // What a sync left here, and files it never touches.
    std::fs::write(dir.path().join("src/a.txt"), "synced\n").unwrap();
    std::fs::write(dir.path().join("synced.txt"), "synced\n").unwrap();
    std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
    std::fs::write(dir.path().join("node_modules/m"), "m").unwrap();
    std::fs::write(dir.path().join("x.log"), "log").unwrap();
    let index = std::fs::read(dir.path().join(".git/index")).unwrap();
    let left = snapshot(&p, trees.path()).await.unwrap();
    assert_eq!(std::fs::read(dir.path().join(".git/index")).unwrap(), index);
    assert!(
        unsynced(&p, Some(&left), trees.path(), &skip)
            .await
            .unwrap()
            .is_empty()
    );

    // The user's edits since.
    std::fs::write(dir.path().join("src/a.txt"), "mine\n").unwrap();
    std::fs::write(dir.path().join("mine.txt"), "mine\n").unwrap();
    std::fs::remove_file(dir.path().join("synced.txt")).unwrap();
    let got = unsynced(&p, Some(&left), trees.path(), &skip)
        .await
        .unwrap();
    assert_eq!(
        names(&got),
        [
            ("mine.txt", "new"),
            ("src/a.txt", "modified"),
            ("synced.txt", "deleted")
        ]
    );
    // An unknown snapshot: against the commit.
    let gone = "0123456789012345678901234567890123456789";
    let got = unsynced(&p, Some(gone), trees.path(), &skip).await.unwrap();
    assert_eq!(
        names(&got),
        [("mine.txt", "new"), ("src/a.txt", "modified")]
    );

    stash(&p, &["src/a.txt".into(), "mine.txt".into()], "Civet")
        .await
        .unwrap();
    assert!(
        unsynced(&p, None, trees.path(), &skip)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(dir.path().join("x.log").is_file());
}

#[test]
fn the_ports_an_ssh_host_forwards() {
    let forwards = "user me\nlocalforward 8080 [localhost]:8080\nlocalforward [127.0.0.1]:5173 [localhost]:3000\nlocalforward /tmp/a.sock [localhost]:1\nremoteforward 9000 [localhost]:9000\ndynamicforward 1080\n";
    assert_eq!(forwards_in(forwards), [8080, 5173, 1080]);
    assert!(forwards_in(&format!("clearallforwardings yes\n{forwards}")).is_empty());
}

#[test]
fn lsof_output_by_process() {
    let out = "p12\ncnode\nf21\nn[::1]:3000\nf22\nn*:3001\np40\ncssh\nf7\nn127.0.0.1:5173\n";
    let got: Vec<_> = by_process(out)
        .into_iter()
        .map(|l| (l.pid, l.command, l.name))
        .collect();
    assert_eq!(
        got,
        [
            ("12", "node", "[::1]:3000"),
            ("12", "node", "*:3001"),
            ("40", "ssh", "127.0.0.1:5173"),
        ]
    );
}

#[tokio::test]
async fn submodules_and_nested_repositories_are_left_alone() {
    let (dir, lib) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let trees = tempfile::tempdir().unwrap();
    let p = repo(dir.path()).await;
    let lib = repo(lib.path()).await;
    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &lib,
        "vendor/lib",
    ];
    git_out(&p, &add).await.unwrap();
    git_out(&p, &["commit", "-q", "-m", "lib"]).await.unwrap();
    git_out(
        &p,
        &[
            "clone",
            "-q",
            &lib,
            dir.path().join("tool").to_str().unwrap(),
        ],
    )
    .await
    .unwrap();
    std::fs::write(dir.path().join("vendor/lib/src/a.txt"), "mine\n").unwrap();
    let got = ignore_paths(&p, &[]).await.unwrap();
    for want in ["/vendor/lib", "/tool"] {
        assert!(got.iter().any(|g| g == want), "{want} in {got:?}");
    }
    // Not synced, so nothing there is about to be overwritten.
    let edits = unsynced(&p, None, trees.path(), &[]).await.unwrap();
    assert_eq!(names(&edits), []);
}

#[tokio::test]
async fn edits_git_was_told_to_overlook_are_found_and_stashed() {
    let (dir, trees) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    let [a, b] = ["src/a.txt", "b.txt"].map(|f| dir.path().join(f));
    std::fs::write(&b, "two\n").unwrap();
    std::fs::write(dir.path().join("gone.txt"), "three\n").unwrap();
    git_out(&p, &["add", "-A"]).await.unwrap();
    git_out(&p, &["commit", "-q", "-m", "two"]).await.unwrap();
    for args in [
        ["update-index", "--assume-unchanged", "src/a.txt"],
        ["update-index", "--skip-worktree", "b.txt"],
        ["update-index", "--skip-worktree", "gone.txt"],
    ] {
        git_out(&p, &args).await.unwrap();
    }
    std::fs::write(&a, "mine\n").unwrap();
    std::fs::write(&b, "mine\n").unwrap();
    // As in a sparse checkout: not there, so nothing to lose.
    std::fs::remove_file(dir.path().join("gone.txt")).unwrap();
    let flags = async || git_out(&p, &["ls-files", "-v"]).await.unwrap();
    let before = flags().await;

    let got = unsynced(&p, None, trees.path(), &[]).await.unwrap();
    assert_eq!(
        names(&got),
        [("b.txt", "modified"), ("src/a.txt", "modified")]
    );
    assert_eq!(flags().await, before);

    let paths: Vec<String> = got.into_iter().map(|f| f.path).collect();
    stash(&p, &paths, "Civet").await.unwrap();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "one\n");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "two\n");
    assert_eq!(flags().await, before);
    let saved = git_out(&p, &["show", "stash@{0}:src/a.txt"]).await.unwrap();
    assert_eq!(saved, "mine\n");
}

#[tokio::test]
async fn a_deleted_file_only_the_sync_knew_doesnt_break_the_stash() {
    let (dir, trees) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    std::fs::write(dir.path().join("synced.txt"), "x\n").unwrap();
    let left = snapshot(&p, trees.path()).await.unwrap();
    std::fs::remove_file(dir.path().join("synced.txt")).unwrap();
    let paths = async || -> Vec<String> {
        let got = unsynced(&p, Some(&left), trees.path(), &[]).await.unwrap();
        got.into_iter().map(|f| f.path).collect()
    };
    assert_eq!(paths().await, ["synced.txt"]);
    // Nothing of it to keep.
    stash(&p, &paths().await, "Civet").await.unwrap();
    assert_eq!(git_out(&p, &["stash", "list"]).await.unwrap(), "");

    std::fs::write(dir.path().join("src/a.txt"), "mine\n").unwrap();
    assert_eq!(paths().await, ["src/a.txt", "synced.txt"]);
    stash(&p, &paths().await, "Civet").await.unwrap();
    let a = std::fs::read_to_string(dir.path().join("src/a.txt")).unwrap();
    assert_eq!(a, "one\n");
}

#[tokio::test]
async fn a_skip_has_no_exceptions() {
    let (dir, trees) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    let skip = ["*.txt".to_owned(), "!a.txt".to_owned()];
    std::fs::write(dir.path().join("src/a.txt"), "mine\n").unwrap();
    // Left alone by the sync, so not at risk: both sides agree.
    let ignored = ignore_paths(&p, &skip).await.unwrap();
    assert!(ignored.contains(&"*.txt".to_owned()));
    assert!(!ignored.contains(&"!a.txt".to_owned()), "{ignored:?}");
    let got = unsynced(&p, None, trees.path(), &skip).await.unwrap();
    assert_eq!(names(&got), []);
    // "a/" is only a directory.
    assert!(skipped("a/b", &["a/".to_owned()]));
    assert!(!skipped("a", &["a/".to_owned()]));
}

#[tokio::test]
async fn exclude_files_also_protect_what_comes_later() {
    let (dir, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    let global = home.path().join("ignore");
    std::fs::write(&global, "*.global\n").unwrap();
    git_out(
        &p,
        &["config", "core.excludesFile", global.to_str().unwrap()],
    )
    .await
    .unwrap();
    std::fs::write(dir.path().join(".git/info/exclude"), "*.local\n").unwrap();
    // None of these exist yet. As in git, a later one wins.
    let got = ignore_paths(&p, &[]).await.unwrap();
    let at = |want: &str| {
        got.iter()
            .position(|g| g == want)
            .unwrap_or_else(|| panic!("{want} in {got:?}"))
    };
    assert!(at("*.global") < at("*.local") && at("*.local") < at("*.log"));
}

#[tokio::test]
async fn checking_writes_nothing_to_the_repository() {
    let (dir, trees) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    let count = async || git_out(&p, &["count-objects"]).await.unwrap();
    let before = count().await;
    std::fs::write(dir.path().join("src/a.txt"), "synced\n").unwrap();
    let left = snapshot(&p, trees.path()).await.unwrap();
    std::fs::write(dir.path().join("src/a.txt"), "mine\n").unwrap();
    let got = unsynced(&p, Some(&left), trees.path(), &[]).await.unwrap();
    assert_eq!(names(&got), [("src/a.txt", "modified")]);
    assert_eq!(count().await, before);
}

#[tokio::test]
async fn an_lfs_download_is_no_edit_and_stays_out_of_a_stash() {
    let (dir, trees) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    // sha256 of "hello\n".
    let pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03\nsize 6\n";
    let [a, b] = ["a.bin", "b.bin"].map(|f| dir.path().join(f));
    std::fs::write(&a, pointer).unwrap();
    std::fs::write(&b, pointer).unwrap();
    git_out(&p, &["add", "-A"]).await.unwrap();
    git_out(&p, &["commit", "-q", "-m", "lfs"]).await.unwrap();
    std::fs::write(&a, "hello\n").unwrap();
    std::fs::write(&b, "jello\n").unwrap();
    let got = unsynced(&p, None, trees.path(), &[]).await.unwrap();
    assert_eq!(names(&got), [("b.bin", "modified")]);
    stash(&p, &["b.bin".into()], "Civet").await.unwrap();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "hello\n");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), pointer);
}

/// A `mutagen` that logs its arguments and lists `sessions`.
#[cfg(unix)]
fn fake(dir: &Path, sessions: &str) -> Mutagen {
    use std::os::unix::fs::PermissionsExt as _;
    let program = dir.join("mutagen");
    let log = dir.join("log");
    std::fs::write(dir.join("sessions"), sessions).unwrap();
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nif [ \"$2\" = list ]; then cat '{}'; fi\n",
            log.display(),
            dir.join("sessions").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    Mutagen {
        program,
        env: Vec::new(),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn starting_replaces_only_civets_session() {
    let (bin, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    let req = SyncRequest {
        source: SyncSource::Ssh {
            destination: "box".into(),
            port: None,
            path: "/w/a".into(),
        },
        checkout: p.clone(),
        skip: vec!["dist".into()],
        own_config: false,
        config_dir: bin.path().join("cfg"),
    };
    let ours = r#"[{"status":"watching","successfulCycles":2,"labels":{"civet-checkout":"x"}}]"#;
    let m = fake(bin.path(), ours);
    m.start(&req).await.unwrap();
    let log = std::fs::read_to_string(bin.path().join("log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    let label = selector(&p);
    assert!(lines[1].starts_with("sync terminate") && lines[1].contains(&label));
    assert!(lines[2].contains("--mode=one-way-replica"));
    assert!(
        lines[2].ends_with(&format!("-- box:/w/a {p}")),
        "{}",
        lines[2]
    );
    assert!(lines[3].starts_with("sync flush"));
    let cfg = bin.path().join(format!("cfg/sync-{}.yml", checkout_id(&p)));
    let cfg = std::fs::read_to_string(cfg).unwrap();
    assert!(
        cfg.contains("- \"dist\"") && cfg.ends_with("- \".git\"\n"),
        "{cfg}"
    );

    // The user's own session on the same directory: nothing is changed.
    let theirs = format!(
        r#"[{{"name":"mine","status":"watching","beta":{{"protocol":"local","path":"{p}"}}}}]"#
    );
    std::fs::write(bin.path().join("log"), "").unwrap();
    let m = fake(bin.path(), &theirs);
    let e = m.start(&req).await.unwrap_err();
    assert!(e.message.contains("mutagen sync pause mine"), "{e}");
    let log = std::fs::read_to_string(bin.path().join("log")).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
}

/// Against a real Mutagen. Only with its own daemon, never the user's: run
/// `MUTAGEN_DATA_DIRECTORY=<dir> mutagen daemon run`, then this with
/// `CIVET_TEST_MUTAGEN_DIR=<dir>`.
#[tokio::test]
#[ignore = "needs a scratch Mutagen daemon"]
async fn mirrors_a_linked_worktree() {
    let data = std::env::var("CIVET_TEST_MUTAGEN_DIR").expect("CIVET_TEST_MUTAGEN_DIR");
    let m = Mutagen {
        env: vec![("MUTAGEN_DATA_DIRECTORY".into(), data)],
        ..Mutagen::find().unwrap()
    };
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = repo(dir.path()).await;
    let wt = other.path().join("wt");
    let w = wt.to_str().unwrap().to_owned();
    git_out(&p, &["worktree", "add", "-q", &w, "-b", "b"])
        .await
        .unwrap();
    std::fs::write(wt.join("src/a.txt"), "two\n").unwrap();
    std::fs::create_dir_all(dir.path().join("target")).unwrap();
    std::fs::write(dir.path().join("target/x"), "x").unwrap();
    std::fs::write(dir.path().join(".env"), "secret").unwrap();
    std::fs::write(
        dir.path().join("mutagen.yml"),
        "sync:\n  defaults:\n    symlink:\n      mode: ignore\n",
    )
    .unwrap();
    m.start(&SyncRequest {
        source: SyncSource::Local(w),
        checkout: p.clone(),
        skip: vec![".env".into(), "mutagen.yml".into()],
        own_config: true,
        config_dir: other.path().join("cfg"),
    })
    .await
    .unwrap();
    let read = |f: &str| std::fs::read_to_string(dir.path().join(f)).unwrap();
    assert_eq!(read("src/a.txt"), "two\n");
    assert_eq!(
        (read("target/x"), read(".env")),
        ("x".into(), "secret".into())
    );
    assert!(dir.path().join(".git").is_dir());
    // Ignored files made later survive too.
    std::fs::write(dir.path().join("late.log"), "x").unwrap();
    m.sync(
        &["flush", &format!("--label-selector={}", selector(&p))],
        COMMAND,
    )
    .await
    .unwrap();
    assert!(dir.path().join("late.log").is_file());
    assert_ne!(m.status(&p).await.unwrap(), SyncStatus::Missing);
    m.stop(&p).await.unwrap();
    assert_eq!(m.status(&p).await.unwrap(), SyncStatus::Missing);
}

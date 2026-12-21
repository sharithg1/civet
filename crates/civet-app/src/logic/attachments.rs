//! Files and images attached to a new thread's first prompt (the
//! threads view's composer, `views::new_thread`): picked, dropped from the
//! Finder, or pasted (a screenshot, or files copied in the Finder).
//!
//! They are uploaded to the thread's host when it starts (a file on This
//! Mac is used where it is; on a remote host, it and pasted images land in
//! a fresh temp directory there, as a pane's drop or image paste do), and
//! their paths go at the end of the task, where the agent reads them.

use std::sync::Arc;

use crate::logic::file_drop::is_image_path;

/// Where an attachment's bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentSource {
    /// A file on this Mac.
    Local(String),
    /// Pasted data (a screenshot), named [`Attachment::name`] on the host.
    Bytes(Arc<Vec<u8>>),
}

/// One attachment of the composer's draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// The draft's own id for it (its chip, its removal).
    pub id: u64,
    /// The file's name.
    pub name: String,
    pub source: AttachmentSource,
}

impl Attachment {
    /// A file on this Mac, by its path.
    pub fn local(id: u64, path: &str) -> Self {
        let name = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(path)
            .to_owned();
        Self {
            id,
            name,
            source: AttachmentSource::Local(path.to_owned()),
        }
    }

    /// Pasted data, to be stored as `name`.
    pub fn bytes(id: u64, name: String, data: Vec<u8>) -> Self {
        Self {
            id,
            name,
            source: AttachmentSource::Bytes(Arc::new(data)),
        }
    }

    /// An image, by its name's extension: its chip shows an image icon.
    pub fn is_image(&self) -> bool {
        is_image_path(&self.name)
    }
}

/// Adds the local files at `paths` to `list` (ids from `next`), skipping
/// ones already attached. How many were added.
pub fn add_local(list: &mut Vec<Attachment>, next: &mut u64, paths: &[String]) -> usize {
    let mut added = 0;
    for p in paths {
        let attached = list
            .iter()
            .any(|a| matches!(&a.source, AttachmentSource::Local(l) if l == p));
        if attached || p.is_empty() {
            continue;
        }
        *next += 1;
        list.push(Attachment::local(*next, p));
        added += 1;
    }
    added
}

/// The task as the agent gets it: `prompt`, then the attachments' paths on
/// its host (none: the prompt as it is).
pub fn prompt_with(prompt: &str, paths: &[String]) -> String {
    if paths.is_empty() {
        return prompt.to_owned();
    }
    let mut out = prompt.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(if paths.len() == 1 {
        "Attached file (read it):"
    } else {
        "Attached files (read them):"
    });
    for p in paths {
        out.push_str("\n- ");
        out.push_str(p);
    }
    out
}

/// "3 files", "1 image": the upload row's count.
pub fn count_label(list: &[Attachment]) -> String {
    let n = list.len();
    let images = list.iter().filter(|a| a.is_image()).count();
    let noun = if images == n { "image" } else { "file" };
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_files_are_named_by_their_basename_and_never_twice() {
        let mut list = Vec::new();
        let mut next = 0;
        let added = add_local(
            &mut list,
            &mut next,
            &[
                "/Users/me/Desktop/shot one.png".into(),
                "/tmp/notes.md".into(),
                "/tmp/notes.md".into(),
            ],
        );
        assert_eq!(added, 2);
        assert_eq!(list[0].name, "shot one.png");
        assert!(list[0].is_image());
        assert_eq!(list[1].name, "notes.md");
        assert!(!list[1].is_image());
        assert_eq!((list[0].id, list[1].id), (1, 2));
        // Again: nothing new.
        assert_eq!(
            add_local(&mut list, &mut next, &["/tmp/notes.md".into()]),
            0
        );
        assert_eq!(Attachment::local(9, "/a/dir/").name, "dir");
    }

    #[test]
    fn the_paths_go_after_the_task() {
        assert_eq!(prompt_with("Fix it", &[]), "Fix it");
        assert_eq!(
            prompt_with("Fix the layout\n", &["/tmp/u/shot.png".into()]),
            "Fix the layout\n\nAttached file (read it):\n- /tmp/u/shot.png"
        );
        assert_eq!(
            prompt_with("", &["/a b/x.png".into(), "/c.txt".into()]),
            "Attached files (read them):\n- /a b/x.png\n- /c.txt"
        );
    }

    #[test]
    fn the_count_says_images_when_they_all_are() {
        let img = Attachment::bytes(1, "clipboard-1.png".into(), vec![1, 2, 3]);
        let doc = Attachment::local(2, "/tmp/spec.pdf");
        assert_eq!(count_label(std::slice::from_ref(&img)), "1 image");
        assert_eq!(count_label(&[img.clone(), img.clone()]), "2 images");
        assert_eq!(count_label(&[img.clone(), doc]), "2 files");
    }
}

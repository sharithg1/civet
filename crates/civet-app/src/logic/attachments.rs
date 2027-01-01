//! Files and images attached to a new thread's first prompt (the
//! threads view's composer, `views::new_thread`): picked, dropped from the
//! Finder, or pasted (a screenshot, or files copied in the Finder).
//!
//! They are uploaded to the thread's host when it starts (a file on This
//! Mac is used where it is; on a remote host, it and pasted images land in
//! a fresh temp directory there, as a pane's drop or image paste do), and
//! their paths go at the end of the task, where the agent reads them. A
//! pasted image goes where it was pasted instead (`views::pasted_images`).

use std::sync::Arc;

use civet_proto::{image_mark, image_marks};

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

/// The task as an agent in a terminal gets it: `prompt`, with the paths of
/// what it marks ([`image_marks`]) at the marks and those of the other
/// attachments at its end (none: the prompt as it is).
pub fn prompt_with(prompt: &str, paths: &[String]) -> String {
    if paths.is_empty() {
        return prompt.to_owned();
    }
    let mut placed = vec![false; paths.len()];
    let mut out = String::new();
    let mut at = 0;
    for (range, n) in image_marks(prompt) {
        out.push_str(&prompt[at..range.end]);
        at = range.end;
        if let Some(path) = paths.get(n - 1)
            && !std::mem::replace(&mut placed[n - 1], true)
        {
            out.push_str(&format!("({path})"));
        }
    }
    out.push_str(&prompt[at..]);
    let rest: Vec<&String> = paths
        .iter()
        .zip(placed)
        .filter_map(|(p, placed)| (!placed).then_some(p))
        .collect();
    if rest.is_empty() {
        return out;
    }
    out.truncate(out.trim_end().len());
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(if rest.len() == 1 {
        "Attached file (read it):"
    } else {
        "Attached files (read them):"
    });
    for p in rest {
        out.push_str("\n- ");
        out.push_str(p);
    }
    out
}

/// `text` with the number of each mark of one of `known` images changed.
pub fn renumbered(text: &str, known: usize, mut to: impl FnMut(usize) -> usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, n) in image_marks(text) {
        if n <= known {
            out.push_str(&text[at..range.start]);
            out.push_str(&image_mark(to(n)));
            at = range.end;
        }
    }
    out.push_str(&text[at..]);
    out
}

/// A message's parts in the order they are read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    /// The file with this index, at its mark.
    File(usize),
}

/// `text` cut at the marks of its `files` files, and the files it doesn't
/// mark. A file that is marked again stays a word.
pub fn pieces(text: &str, files: usize) -> (Vec<Piece>, Vec<usize>) {
    let mut placed = vec![false; files];
    let mut out = Vec::new();
    let say = |s: &str, out: &mut Vec<Piece>| {
        if !s.trim().is_empty() {
            out.push(Piece::Text(s.trim().to_owned()));
        }
    };
    let mut at = 0;
    for (range, n) in image_marks(text) {
        if n > files || std::mem::replace(&mut placed[n - 1], true) {
            continue;
        }
        say(&text[at..range.start], &mut out);
        out.push(Piece::File(n - 1));
        at = range.end;
    }
    say(&text[at..], &mut out);
    let rest = (0..files).filter(|i| !placed[*i]).collect();
    (out, rest)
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
    fn a_marked_path_goes_to_its_mark() {
        assert_eq!(
            prompt_with(
                "Make [Image #1] like [Image #2], not [Image #1] or [Image #9]",
                &["/a.png".into(), "/b.png".into(), "/c.txt".into()]
            ),
            "Make [Image #1](/a.png) like [Image #2](/b.png), not [Image #1] or [Image #9]\n\n\
             Attached file (read it):\n- /c.txt"
        );
        assert_eq!(
            prompt_with("[Image #1] ", &["/a.png".into()]),
            "[Image #1](/a.png) "
        );
    }

    #[test]
    fn a_message_is_cut_at_its_marks() {
        let text = |s: &str| Piece::Text(s.into());
        assert_eq!(
            pieces("see [Image #2]\nand [Image #2] [Image #7]", 2),
            (
                vec![
                    text("see"),
                    Piece::File(1),
                    text("and [Image #2] [Image #7]")
                ],
                vec![0]
            )
        );
        assert_eq!(pieces("[Image #1]", 1), (vec![Piece::File(0)], vec![]));
        assert_eq!(pieces("[Image #1]", 0), (vec![text("[Image #1]")], vec![]));
    }

    #[test]
    fn only_known_marks_are_renumbered() {
        assert_eq!(
            renumbered("[Image #1] [Image #2] [Image #3]", 2, |n| n + 4),
            "[Image #5] [Image #6] [Image #3]"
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

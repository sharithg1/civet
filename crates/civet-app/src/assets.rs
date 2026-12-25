//! Civet's embedded files (the app icon, the agent logos) in front of the
//! Lucide icons the app uses beyond gpui-component's default set, in front
//! of kit's fonts and gpui-component's icons.
//!
//! `kit::chrome::IconName` names the whole Lucide set, but only the icons
//! listed in [`LucideIcons`] are embedded: add a name there when a view
//! starts using it (an unlisted one logs "could not find asset" and draws
//! nothing; `tests::every_icon_the_app_names_is_embedded` catches it).

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};
use rust_embed::RustEmbed;

#[derive(RustEmbed, Debug)]
#[folder = "assets"]
#[include = "icons/*.svg"]
#[include = "*.png"]
pub struct CivetAssets;

gpui_component_assets::icon_assets!(pub LucideIcons, [
    // The threads view's Snooze / Unsnooze.
    AlarmClock,
    AlarmClockOff,
    Archive,
    ArchiveRestore,
    Activity,
    ArrowDownToLine,
    ArrowLeftToLine,
    ArrowRightLeft,
    ArrowRightToLine,
    Brush,
    // The sidebar's project menu (Show all sessions).
    ChevronsUpDown,
    CloudUpload,
    // The status bar's Keep Mac Awake cup.
    Coffee,
    CornerDownLeft,
    Diff,
    Eraser,
    FileBraces,
    FileCode,
    FileImage,
    FolderGit2,
    FolderMinus,
    FolderPlus,
    GitBranch,
    GitBranchPlus,
    GitMerge,
    Keyboard,
    Laptop,
    Layers,
    ListEnd,
    Lock,
    // The threads view's Ask marker.
    MessageCircleQuestionMark,
    // kit's colour theme picker (its header).
    Palette,
    // The sidebar project menu's Unpin.
    PinOff,
    // The new-thread composer's attachments: Attach, and a file's chip.
    Paperclip,
    FileText,
    // The browser tab's Reload button.
    RotateCw,
    // The file tab's Save button.
    Save,
    // The threads view's running servers: Run, and the live thread.
    Play,
    Radio,
    Send,
    // The new-thread composer's Options.
    SlidersHorizontal,
    Server,
    SquarePen,
    Terminal,
    Trash,
    // The file tab's conflict banner.
    TriangleAlert,
    X,
    // Phase 5a: the Files tab, file view and Ports tab.
    ChevronsDownUp,
    ClipboardPaste,
    Code,
    CopyPlus,
    FileArchive,
    FileCog,
    FileLock,
    FilePlus,
    FileSymlink,
    FileTerminal,
    FolderPlus,
    Pencil,
    Pin,
    Scissors,
    // Agent chats (views/chat).
    ArrowDown,
    ArrowUp,
    Bot,
    Brain,
    Circle,
    CircleAlert,
    CircleCheck,
    CircleDashed,
    CircleDot,
    CircleQuestionMark,
    Clock,
    CornerDownRight,
    Ellipsis,
    FilePen,
    Gauge,
    Globe,
    ListTodo,
    LogIn,
    Plug,
    Square,
    SquareTerminal,
    Unplug,
]);

/// The app's asset source: [`CivetAssets`], [`LucideIcons`], then kit's.
#[derive(Debug, Clone, Copy, Default)]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(file) = CivetAssets::get(path) {
            return Ok(Some(file.data));
        }
        if let Some(svg) = LucideIcons.load(path)? {
            return Ok(Some(svg));
        }
        kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut entries: Vec<SharedString> = CivetAssets::iter()
            .filter(|name| name.starts_with(path))
            .map(|name| SharedString::from(name.into_owned()))
            .collect();
        entries.extend(LucideIcons.list(path)?);
        entries.extend(kit::assets::Assets.list(path)?);
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// kit's colour theme picker draws `IconName::Palette`, which isn't in
    /// gpui-component's default set.
    #[test]
    fn kits_theme_picker_icon_is_embedded() {
        assert!(Assets.load("icons/palette.svg").unwrap().is_some());
    }

    /// Every `IconName::X` written in the app's sources loads.
    #[test]
    fn every_icon_the_app_names_is_embedded() {
        let mut missing = Vec::new();
        let dirs = [
            concat!(env!("CARGO_MANIFEST_DIR"), "/src"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/examples"),
        ];
        let mut stack: Vec<std::path::PathBuf> = dirs.iter().map(Into::into).collect();
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                if p.extension().is_none_or(|x| x != "rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&p).unwrap();
                for (i, _) in src.match_indices("IconName::") {
                    let name: String = src[i + 10..]
                        .chars()
                        .take_while(char::is_ascii_alphanumeric)
                        .collect();
                    if name.is_empty() || !name.starts_with(|c: char| c.is_ascii_uppercase()) {
                        continue;
                    }
                    let path = format!("icons/{}.svg", kebab(&name));
                    if Assets.load(&path).ok().flatten().is_none() && !missing.contains(&path) {
                        missing.push(path);
                    }
                }
            }
        }
        assert!(missing.is_empty(), "add to LucideIcons: {missing:?}");
    }

    /// `ArrowRightLeft` → `arrow-right-left`, `Trash2` → `trash-2`.
    fn kebab(name: &str) -> String {
        let mut out = String::new();
        let mut prev: Option<char> = None;
        for c in name.chars() {
            let boundary = match prev {
                Some(p) => {
                    (c.is_ascii_uppercase() && (p.is_ascii_lowercase() || p.is_ascii_digit()))
                        || (c.is_ascii_digit() && p.is_ascii_alphabetic())
                }
                None => false,
            };
            if boundary {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
            prev = Some(c);
        }
        out
    }
}

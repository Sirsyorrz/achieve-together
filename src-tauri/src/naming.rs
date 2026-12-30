//! Names finished recordings after the player, the game and the host's hour.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::source_record;
use crate::wire::Splits;

/// How long OBS and scripts that move recordings get before a file is touched. Such scripts
/// look for the name OBS gave it, so renaming first would make them miss it.
const SETTLE: Duration = Duration::from_secs(15);
/// Tells a recording from a replay saved in the second it began.
const SHORTEST: Duration = Duration::from_secs(5);
/// How many folders below the recording folder a script may have moved a file.
const DEPTH: usize = 3;
const FORGET_AFTER: i64 = 7 * 24 * 60 * 60_000;

/// A recording that still has the name OBS gave it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub path: PathBuf,
    /// The first file of the same recording.
    pub recording: PathBuf,
    pub began: i64,
    pub ended: Option<i64>,
    pub label: Option<String>,
}

/// Kept with the room, so names stay unique across sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Names {
    pub pending: Vec<Pending>,
    /// How many files each label was given to.
    used: BTreeMap<String, u32>,
}

impl Names {
    pub fn add(&mut self, path: &Path, recording: &Path, began: i64) {
        self.pending.push(Pending {
            path: path.into(),
            recording: recording.into(),
            began,
            ended: None,
            label: None,
        });
    }

    pub fn end(&mut self, path: &Path, at: i64) {
        for file in self.pending.iter_mut().filter(|f| f.path == path) {
            file.ended.get_or_insert(at);
        }
    }

    /// Ends files that OBS isn't recording any more, but the app didn't see end.
    pub fn end_others(&mut self, current: Option<&Path>) {
        for file in self.pending.iter_mut().filter(|f| Some(f.path.as_path()) != current) {
            file.ended.get_or_insert(file.began);
        }
    }

    pub fn open_file_of(&self, recording: &Path) -> Option<&Pending> {
        self.pending.iter().rfind(|f| f.ended.is_none() && f.recording == recording)
    }

    pub fn update(&mut self, splits: Option<Splits>, now: i64) {
        self.pending.retain(|f| now - f.began < FORGET_AFTER);
        for file in self.pending.iter_mut().filter(|f| f.label.is_none()) {
            let Some(label) = splits.and_then(|s| s.label(file.began, file.ended)) else {
                continue;
            };
            let count = self.used.entry(label.clone()).or_default();
            *count += 1;
            file.label = Some(match *count {
                1 => label,
                part => format!("{label} part {part}"),
            });
        }
    }

    /// Finished files that can be named, as far as the log knows.
    pub fn due(&self, now: i64) -> Vec<Pending> {
        let settled = |f: &&Pending| {
            f.label.is_some() && f.ended.is_some_and(|e| now - e >= SETTLE.as_millis() as i64)
        };
        self.pending.iter().filter(settled).cloned().collect()
    }
}

/// The characters Windows allows in file names. `%` starts a code in OBS.
pub fn safe(text: &str) -> String {
    let kept = text.chars().filter(|c| !c.is_control() && !r#"%\/:*?"<>|"#.contains(*c));
    kept.collect::<String>().trim().to_string()
}

/// Whether OBS or Source Record named this file after the player.
pub fn is_named_after(path: &Path, player: &str) -> bool {
    is_named(path, player) || is_named(path, &source_record::file_prefix(player))
}

/// Whether a file name is this text and a date.
pub fn is_named(path: &Path, prefix: &str) -> bool {
    // OBS can be set to avoid spaces.
    let plain = |text: &str| text.replace('_', " ");
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let prefix = safe(prefix);
    let start = name.len() - from_date(&name).map_or(0, str::len);
    !prefix.is_empty() && start > 0 && plain(&name[..start]).trim() == plain(&prefix)
}

/// The end of a file name from its date on, which stays when scripts change what's before it.
fn from_date(name: &str) -> Option<&str> {
    let is_date = |text: &[u8]| {
        text.iter().zip(b"0000-00-00").all(|(c, shape)| match shape {
            b'0' => c.is_ascii_digit(),
            _ => c == shape,
        })
    };
    let at = name.as_bytes().windows(10).position(is_date)?;
    name.get(at..)
}

/// Renames the file, wherever it is now if scripts may have `moved` it. Nothing if it can't be
/// found or isn't ready yet.
pub fn rename(path: &Path, name: &str, began: SystemTime, moved: bool) -> Result<Option<PathBuf>> {
    let original = path.file_name().unwrap_or_default().to_string_lossy();
    let (Some(end), Some(folder)) = (from_date(&original), path.parent()) else { return Ok(None) };
    let mut found = Vec::new();
    if moved {
        search(folder, end, DEPTH, &mut found);
    } else if path.exists() {
        found.push(path.into());
    }
    found.retain(|f| f == path || modified(f).is_some_and(|m| m > began + SHORTEST));
    // Two of them means a script is still copying it.
    let [file] = &found[..] else { return Ok(None) };
    let quiet = modified(file).and_then(|m| m.elapsed().ok()).is_some_and(|age| age >= SETTLE);
    if !quiet {
        return Ok(None);
    }
    let extension = file.extension().unwrap_or_default().to_string_lossy();
    let target = (1..)
        .map(|n| match n {
            1 => file.with_file_name(format!("{name}.{extension}")),
            n => file.with_file_name(format!("{name} ({n}).{extension}")),
        })
        .find(|target| !target.exists());
    let Some(target) = target else { return Ok(None) };
    std::fs::rename(file, &target)?;
    Ok(Some(target))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn search(folder: &Path, end: &str, depth: usize, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() && depth > 0 {
            search(&entry.path(), end, depth - 1, found);
        } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(end) {
            found.push(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "Sam 2026-01-02 03-04-05.mp4";

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let folder = std::env::temp_dir().join(format!("naming-{}", crate::random_hex(6)));
            std::fs::create_dir_all(folder.join("Card Shop")).unwrap();
            Self(folder)
        }

        fn file(&self, name: &str, age: u64) -> PathBuf {
            let path = self.0.join(name);
            let file = std::fs::File::create(&path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
            path
        }

        fn rename(&self) -> Option<String> {
            self.rename_if(true)
        }

        fn rename_if(&self, moved: bool) -> Option<String> {
            let began = SystemTime::now() - Duration::from_secs(3600);
            let new = rename(&self.0.join(NAME), "Sam hour 01", began, moved).unwrap()?;
            assert!(new.exists());
            Some(new.strip_prefix(&self.0).unwrap().to_string_lossy().replace('\\', "/"))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn renames_in_place_without_overwriting() {
        let folder = Folder::new();
        folder.file("Sam hour 01.mp4", 60);
        folder.file(NAME, 60);
        assert_eq!(folder.rename().as_deref(), Some("Sam hour 01 (2).mp4"));
    }

    #[test]
    fn follows_a_file_a_script_moved_and_renamed() {
        let folder = Folder::new();
        folder.file("Card Shop/Card Shop_2026-01-02 03-04-05.mp4", 60);
        folder.file("Card Shop/Replay 2026-01-02 03-04-05.mp4", 3600);
        assert_eq!(folder.rename().as_deref(), Some("Card Shop/Sam hour 01.mp4"));
    }

    #[test]
    fn waits_for_files_in_use() {
        let folder = Folder::new();
        assert_eq!(folder.rename(), None, "gone");
        folder.file(NAME, 1);
        assert_eq!(folder.rename(), None, "just written");
        folder.file(NAME, 60);
        folder.file("Card Shop/Card Shop_2026-01-02 03-04-05.mp4", 60);
        assert_eq!(folder.rename(), None, "being copied");
        assert_eq!(folder.rename_if(false).as_deref(), Some("Sam hour 01.mp4"));
    }

    #[test]
    fn only_takes_files_named_after_the_player() {
        let named = |name: &str| is_named_after(Path::new(name), "Sam: B");
        assert!(named("/v/Sam B 2026-01-02 03-04-05.mp4"));
        assert!(named("/v/Sam_B_2026-01-02_03-04-05.mp4"));
        assert!(named("/v/Sam_B_gameplay_2026-01-02_03-04-05.mp4"));
        assert!(!named("/v/2026-01-02 03-04-05.mp4"));
        assert!(!named("/v/Sam Bo 2026-01-02 03-04-05.mp4"));
        assert!(!named("/v/Sam B.mp4"));
    }

    #[test]
    fn numbers_files_from_the_same_hour() {
        let mut names = Names::default();
        let splits = Splits { from: 1000, until: None, first: 3 };
        for began in [1000, 2000] {
            names.add(Path::new("a.mp4"), Path::new("a.mp4"), began);
        }
        names.update(Some(splits), 3000);
        let labels: Vec<_> = names.pending.iter().filter_map(|f| f.label.as_deref()).collect();
        assert_eq!(labels, ["hour 03", "hour 03 part 2"]);
    }
}

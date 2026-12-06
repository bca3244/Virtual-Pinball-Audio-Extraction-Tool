//! Removing Audio media without losing it, and putting it back. Each removal
//! is a batch folder `<cache>\removed\<unix time>\` holding the files and a
//! `restore.txt` manifest (`<GameName>\t<file in batch>\t<original path>`
//! per line), so a restore knows where every file goes.

use crate::popper;
use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "restore.txt";

/// `<cache>\removed`.
pub fn root(cache_dir: &Path) -> PathBuf {
    cache_dir.join("removed")
}

/// A new batch folder for a removal starting now.
pub fn new_batch(cache_dir: &Path) -> PathBuf {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut dir = root(cache_dir).join(t.to_string());
    let mut n = 1;
    while dir.exists() {
        dir = root(cache_dir).join(format!("{t}-{n}"));
        n += 1;
    }
    dir
}

/// Moves a file, across drives too, never replacing anything at `to` (a
/// plain rename would, on Windows: a backup of the same name made at the
/// same moment by another run must survive). On failure the file is where
/// it was and nothing is left at `to`.
fn move_file(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        anyhow::bail!("{} exists already", to.display());
    }
    match rename_no_replace(from, to) {
        Ok(()) => return Ok(()),
        // Taken meanwhile, or in use (Popper playing it?): left as it was.
        Err(e) if !cross_device(&e) => {
            return Err(anyhow::Error::from(e).context(format!(
                "moving {} to {}",
                from.display(),
                to.display()
            )))
        }
        Err(_) => {}
    }
    // Another drive: a copy, then the original deleted.
    copy_new(from, to)
        .map_err(|e| e.context(format!("copying {} to {}", from.display(), to.display())))?;
    if let Err(e) = std::fs::remove_file(from) {
        // In use (Popper playing it?): leave it where it was.
        let _ = std::fs::remove_file(to);
        return Err(anyhow::Error::from(e).context(format!("removing {}", from.display())));
    }
    Ok(())
}

/// A rename that fails rather than replace: `MoveFileExW` without
/// REPLACE_EXISTING (same volume only; an open file fails cleanly).
#[cfg(windows)]
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (f, t) = (wide(from), wide(to));
    unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

/// Elsewhere: a hard link (fails if `to` exists), then the old name removed.
#[cfg(not(windows))]
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::hard_link(from, to)?;
    if let Err(e) = std::fs::remove_file(from) {
        let _ = std::fs::remove_file(to);
        return Err(e);
    }
    Ok(())
}

/// The rename failed only because `to` is on another drive (or the file
/// system can't link): worth a copy.
fn cross_device(e: &std::io::Error) -> bool {
    // ERROR_NOT_SAME_DEVICE on Windows, EXDEV elsewhere; EPERM/ENOTSUP
    // where hard links aren't supported.
    matches!(e.raw_os_error(), Some(17) if cfg!(windows))
        || (!cfg!(windows)
            && (e.kind() == std::io::ErrorKind::CrossesDevices
                || e.kind() == std::io::ErrorKind::Unsupported
                || e.raw_os_error() == Some(1)))
}

/// Copies `from` to a `to` that mustn't exist yet, keeping its modified
/// time (how this tool knows the audio it installed); nothing is left at
/// `to` if the copy fails partway.
fn copy_new(from: &Path, to: &Path) -> Result<()> {
    let mut src = std::fs::File::open(from)?;
    let modified = src.metadata()?.modified()?;
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    let copied = std::io::copy(&mut src, &mut dst)
        .and_then(|_| dst.set_modified(modified))
        .and_then(|()| dst.sync_all());
    drop(dst);
    if let Err(e) = copied {
        let _ = std::fs::remove_file(to);
        return Err(e.into());
    }
    Ok(())
}

/// A plain `Game.<ext>` whose place another plain `Game.<any audio ext>`
/// has taken: restoring it beside that would leave Popper two files.
/// Files this same restore put back (`back`) don't count.
fn plain_taken(original: &Path, game: &str, back: &[PathBuf]) -> Option<PathBuf> {
    let stem = original.file_stem()?.to_str()?.to_lowercase();
    if stem != game.to_lowercase() {
        return None;
    }
    let media = original.parent()?.parent()?;
    popper::audio_files(media, game).into_iter().find(|p| {
        !back.contains(p)
            && p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.to_lowercase() == stem)
    })
}

/// Moves all of the game's Audio media into `batch` and notes where each
/// file came from. Returns how many files were moved.
pub fn remove_audio(media_dir: &Path, game_name: &str, batch: &Path) -> Result<usize> {
    set_aside(media_dir, game_name, batch).map(|m| m.len())
}

/// Like [`remove_audio`], returning what was moved (for [`put_back`]). If
/// one file can't be moved, the ones before it go back: all or nothing.
pub fn set_aside(media_dir: &Path, game_name: &str, batch: &Path) -> Result<Vec<Item>> {
    set_aside_files(popper::audio_files(media_dir, game_name), game_name, batch)
}

/// [`set_aside`] for the `Game.<ext>` files only (what a new recording
/// replaces), not numbered tracks like `Game01.mp3`.
pub fn set_aside_plain(media_dir: &Path, game_name: &str, batch: &Path) -> Result<Vec<Item>> {
    let lower = game_name.to_lowercase();
    let files = popper::audio_files(media_dir, game_name)
        .into_iter()
        .filter(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.to_lowercase() == lower)
        })
        .collect();
    set_aside_files(files, game_name, batch)
}

fn set_aside_files(files: Vec<PathBuf>, game_name: &str, batch: &Path) -> Result<Vec<Item>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(batch).with_context(|| format!("creating {}", batch.display()))?;
    let mut manifest = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(batch.join(MANIFEST))
        .context("opening the restore list")?;
    let mut moved: Vec<Item> = Vec::new();
    for f in files {
        let one = (|| -> Result<Item> {
            let name = f
                .file_name()
                .context("no file name")?
                .to_string_lossy()
                .into_owned();
            // Two tables in one batch can have files of the same name (the
            // same GameName under two emulators): number the later ones.
            let mut stored = name.clone();
            let mut n = 2;
            while batch.join(&stored).exists() || stored == MANIFEST {
                stored = format!("{n}-{name}");
                n += 1;
            }
            move_file(&f, &batch.join(&stored))?;
            // A file in the batch with no line in the list would be lost:
            // put it back if the line can't be written (one write, so lines
            // from two threads can't interleave).
            let line = format!("{game_name}\t{stored}\t{}\n", f.display());
            if let Err(e) = manifest
                .write_all(line.as_bytes())
                .and_then(|()| manifest.flush())
            {
                let _ = move_file(&batch.join(&stored), &f);
                return Err(anyhow::Error::from(e).context("writing the restore list"));
            }
            Ok(Item {
                game: game_name.to_string(),
                stored: batch.join(&stored),
                original: f.clone(),
            })
        })();
        match one {
            Ok(item) => {
                log::info!(
                    "{game_name}: removed {} (kept in {})",
                    f.display(),
                    batch.display()
                );
                moved.push(item);
            }
            Err(e) => {
                put_back(&moved);
                return Err(e);
            }
        }
    }
    Ok(moved)
}

/// Moves files [`set_aside`] moved back where they were (their lines in the
/// restore list then name nothing, and are passed over).
pub fn put_back(items: &[Item]) {
    for i in items {
        match move_file(&i.stored, &i.original) {
            Ok(()) => log::info!("{}: put {} back", i.game, i.original.display()),
            Err(e) => log::warn!(
                "{}: couldn't put {} back (it's in {}): {e:#}",
                i.game,
                i.original.display(),
                i.stored.display()
            ),
        }
    }
}

pub struct Item {
    pub game: String,
    /// The file in the batch folder.
    pub stored: PathBuf,
    /// Where it was, and goes back to.
    pub original: PathBuf,
}

pub struct Batch {
    pub dir: PathBuf,
    /// Unix seconds the removal started.
    pub time: u64,
    pub items: Vec<Item>,
}

impl Batch {
    /// The tables in this batch, each once, in order.
    pub fn games(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for i in &self.items {
            if !out.contains(&i.game.as_str()) {
                out.push(&i.game);
            }
        }
        out
    }
}

fn read_batch(dir: &Path) -> Option<Batch> {
    let text = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
    let time = dir.file_name()?.to_str()?.split('-').next()?.parse().ok()?;
    let items = text
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '\t');
            let (game, stored, original) = (p.next()?, p.next()?, p.next()?);
            Some(Item {
                game: game.to_string(),
                stored: dir.join(stored),
                original: PathBuf::from(original),
            })
        })
        .filter(|i| i.stored.is_file())
        .collect::<Vec<_>>();
    // A stored name used again after a put-back has two lines: the last
    // one is the file there now.
    let mut items = items;
    items.reverse();
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert(i.stored.clone()));
    items.reverse();
    (!items.is_empty()).then(|| Batch {
        dir: dir.to_path_buf(),
        time,
        items,
    })
}

/// Removal batches that still hold files, newest first.
pub fn list(cache_dir: &Path) -> Vec<Batch> {
    let Ok(entries) = std::fs::read_dir(root(cache_dir)) else {
        return Vec::new();
    };
    let mut out: Vec<Batch> = entries
        .flatten()
        .filter_map(|e| read_batch(&e.path()))
        .collect();
    out.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| b.dir.cmp(&a.dir)));
    out
}

#[derive(Default, Debug)]
pub struct Restored {
    pub restored: usize,
    /// Left in the batch because something is in their place now.
    pub skipped: usize,
    /// Left in the batch because moving them back failed (see the log).
    pub failed: usize,
}

/// Puts a batch's files back where they were. A file whose place is taken
/// (audio added since) stays in the batch rather than overwrite anything.
/// The batch folder is deleted once it's empty (anything not in the list
/// keeps it).
pub fn restore(batch: &Batch) -> Result<Restored> {
    let mut r = Restored::default();
    let mut done_names = std::collections::HashSet::new();
    let mut back: Vec<PathBuf> = Vec::new();
    for i in &batch.items {
        let taken = if i.original.exists() {
            Some(i.original.clone())
        } else {
            plain_taken(&i.original, &i.game, &back)
        };
        if let Some(t) = taken {
            log::warn!(
                "{}: not restored to {}, {} is there now (remove it first)",
                i.game,
                i.original.display(),
                t.display()
            );
            r.skipped += 1;
        } else {
            let done = i
                .original
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .map_err(anyhow::Error::from)
                .and_then(|()| move_file(&i.stored, &i.original));
            match done {
                Ok(()) => {
                    log::info!("{}: restored {}", i.game, i.original.display());
                    r.restored += 1;
                    back.push(i.original.clone());
                    if let Some(n) = i.stored.file_name() {
                        done_names.insert(n.to_string_lossy().into_owned());
                    }
                }
                Err(e) => {
                    log::warn!(
                        "{}: couldn't restore {}: {e:#}",
                        i.game,
                        i.original.display()
                    );
                    r.failed += 1;
                }
            }
        }
    }
    // The list as it is now (a run may have added to this batch meanwhile),
    // less the lines of files just put back; written whole and renamed in.
    let manifest = batch.dir.join(MANIFEST);
    let now = std::fs::read_to_string(&manifest).unwrap_or_default();
    let left: String = now
        .lines()
        .filter(|l| {
            let stored = l.split('\t').nth(1).unwrap_or("");
            !done_names.contains(stored) && batch.dir.join(stored).is_file()
        })
        .map(|l| format!("{l}\n"))
        .collect();
    if left.is_empty() {
        let _ = std::fs::remove_file(&manifest);
        let _ = std::fs::remove_dir(&batch.dir);
    } else if left != now {
        let tmp = batch.dir.join(format!("{MANIFEST}.vpae-part"));
        std::fs::write(&tmp, &left)
            .and_then(|()| std::fs::rename(&tmp, &manifest))
            .context("updating the restore list")?;
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_then_restore_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let (media, media2, cache) = (
            dir.path().join("vpx"),
            dir.path().join("vp9"),
            dir.path().join("cache"),
        );
        for m in [&media, &media2] {
            std::fs::create_dir_all(popper::audio_dir(m)).unwrap();
        }
        let a = popper::audio_dir(&media);
        for f in ["Tron.mp3", "TRON01.ogg", "Tron Legacy.mp3", "Tron.txt"] {
            std::fs::write(a.join(f), f).unwrap();
        }
        std::fs::write(popper::audio_dir(&media2).join("Tron.mp3"), "vp9").unwrap();

        let batch = new_batch(&cache);
        assert_eq!(remove_audio(&media, "Tron", &batch).unwrap(), 2);
        assert_eq!(remove_audio(&media2, "Tron", &batch).unwrap(), 1);
        assert!(popper::existing_audio(&media, "Tron").is_none());
        assert!(popper::existing_audio(&media2, "Tron").is_none());
        assert!(a.join("Tron Legacy.mp3").is_file());

        let batches = list(&cache);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].items.len(), 3);
        assert_eq!(batches[0].games(), vec!["Tron"]);

        // New audio for the VPX table in the meantime: that one file stays put.
        std::fs::write(a.join("Tron.mp3"), "new").unwrap();
        let r = restore(&batches[0]).unwrap();
        assert_eq!((r.restored, r.skipped), (2, 1));
        assert_eq!(std::fs::read_to_string(a.join("Tron.mp3")).unwrap(), "new");
        assert_eq!(
            std::fs::read_to_string(a.join("TRON01.ogg")).unwrap(),
            "TRON01.ogg"
        );
        assert_eq!(
            std::fs::read_to_string(popper::audio_dir(&media2).join("Tron.mp3")).unwrap(),
            "vp9"
        );

        // The skipped file is still listed; once its place is free it goes back.
        let batches = list(&cache);
        assert_eq!(batches[0].items.len(), 1);
        std::fs::remove_file(a.join("Tron.mp3")).unwrap();
        let r = restore(&batches[0]).unwrap();
        assert_eq!((r.restored, r.skipped), (1, 0));
        assert_eq!(
            std::fs::read_to_string(a.join("Tron.mp3")).unwrap(),
            "Tron.mp3"
        );
        assert!(list(&cache).is_empty());
        assert!(!batch.exists());
    }

    #[test]
    fn restore_never_lands_beside_other_audio() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        let audio = popper::audio_dir(&media);
        std::fs::create_dir_all(&audio).unwrap();
        std::fs::write(audio.join("Tron.ogg"), b"old ogg").unwrap();
        std::fs::write(audio.join("Tron.wav"), b"old wav").unwrap();
        let batch = dir.path().join("1700000000");
        assert_eq!(remove_audio(&media, "Tron", &batch).unwrap(), 2);
        // A new recording under another extension.
        std::fs::write(audio.join("Tron.mp3"), b"new").unwrap();
        let r = restore(&read_batch(&batch).unwrap()).unwrap();
        assert_eq!((r.restored, r.skipped, r.failed), (0, 2, 0));
        assert!(!audio.join("Tron.ogg").exists());
        // Once it's removed, both old files come back together.
        std::fs::remove_file(audio.join("Tron.mp3")).unwrap();
        let r = restore(&read_batch(&batch).unwrap()).unwrap();
        assert_eq!((r.restored, r.skipped), (2, 0));
        assert!(!batch.exists());
    }

    #[test]
    fn move_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        assert!(move_file(&a, &b).is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"a");
        assert_eq!(std::fs::read(&b).unwrap(), b"b");
        std::fs::remove_file(&b).unwrap();
        move_file(&a, &b).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&b).unwrap(), b"a");
    }

    #[test]
    fn nothing_to_remove_makes_no_batch() {
        let dir = tempfile::tempdir().unwrap();
        let batch = new_batch(dir.path());
        assert_eq!(remove_audio(dir.path(), "None", &batch).unwrap(), 0);
        assert!(!batch.exists());
        assert!(list(dir.path()).is_empty());
    }

    #[test]
    fn set_aside_then_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        let audio = media.join("Audio");
        std::fs::create_dir_all(&audio).unwrap();
        std::fs::write(audio.join("Tron.mp3"), b"old").unwrap();
        let batch = dir.path().join("batch");
        let moved = set_aside(&media, "Tron", &batch).unwrap();
        assert_eq!(moved.len(), 1);
        assert!(!audio.join("Tron.mp3").exists());
        put_back(&moved);
        assert_eq!(std::fs::read(audio.join("Tron.mp3")).unwrap(), b"old");
        // The batch's line names nothing now, so it isn't listed.
        assert!(read_batch(&batch).is_none());
    }

    #[test]
    fn set_aside_plain_keeps_numbered_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        let audio = media.join("Audio");
        std::fs::create_dir_all(&audio).unwrap();
        for f in ["Tron.mp3", "Tron.ogg", "Tron01.mp3"] {
            std::fs::write(audio.join(f), b"x").unwrap();
        }
        let moved = set_aside_plain(&media, "Tron", &dir.path().join("b")).unwrap();
        assert_eq!(moved.len(), 2);
        assert!(audio.join("Tron01.mp3").is_file());
        assert!(!audio.join("Tron.mp3").exists());
    }
}

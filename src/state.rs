//! What's remembered between runs, in a `data` folder beside the exe
//! (`%LOCALAPPDATA%\vp-audio-extract` when that folder can't be written):
//! encoded clips per ROM (so a table added later on a ROM already recorded
//! is filled in at once) and "gave nothing" verdicts, which hold only while
//! the ROM's files stay the same (adding a parent set or a newer zip tries
//! again).

use anyhow::Result;
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};

pub struct Cache {
    pub dir: PathBuf,
}

/// The fallback when the exe's folder can't be written.
fn legacy_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("vp-audio-extract")
}

/// `data` beside the exe, if it can be written there (not under
/// Program Files, say).
fn portable_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("data");
    std::fs::create_dir_all(&dir).ok()?;
    let probe = dir.join(".write-test");
    std::fs::write(&probe, b"").ok()?;
    let _ = std::fs::remove_file(&probe);
    Some(dir)
}

impl Cache {
    pub fn open(explicit: Option<&Path>) -> Result<Cache> {
        let dir = match explicit {
            Some(d) => d.to_path_buf(),
            None => portable_dir().unwrap_or_else(legacy_dir),
        };
        std::fs::create_dir_all(dir.join("clips"))?;
        std::fs::create_dir_all(dir.join("verdicts"))?;
        Ok(Cache { dir })
    }

    /// `clips\<rom>-<secs>s-v<n>` (no extension: the encoder adds it).
    /// The version keeps clips from an older recorder (which could save
    /// an idle sound board's static as music) from ever being reused.
    pub fn clip_stem(&self, rom: &str, seconds: u32, finish: &crate::capture::Finish) -> PathBuf {
        self.dir
            .join("clips")
            .join(format!("{rom}-{seconds}s-{}-v{CLIP_VERSION}", finish.tag()))
    }

    /// Forgets every cached clip of this ROM at this length, in any format
    /// and from any recorder version.
    pub fn remove_clips(&self, rom: &str, seconds: u32) {
        let prefix = format!("{rom}-{seconds}s").to_ascii_lowercase();
        let Ok(dir) = std::fs::read_dir(self.dir.join("clips")) else {
            return;
        };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            let rest = name.strip_prefix(&prefix);
            if rest.is_some_and(|r| r.starts_with('.') || r.starts_with('-')) {
                if let Err(err) = std::fs::remove_file(e.path()) {
                    log::warn!("couldn't delete {}: {err}", e.path().display());
                }
            }
        }
    }

    /// A clip of this ROM at this length in exactly this format. Files
    /// under 1 KB are leftovers of a failed encode, never a clip.
    pub fn clip(
        &self,
        rom: &str,
        seconds: u32,
        finish: &crate::capture::Finish,
        ext: &str,
    ) -> Option<PathBuf> {
        let p = self.clip_stem(rom, seconds, finish).with_extension(ext);
        std::fs::metadata(&p)
            .is_ok_and(|m| m.is_file() && m.len() >= 1024)
            .then_some(p)
    }

    fn verdict_file(&self, rom: &str) -> PathBuf {
        self.dir.join("verdicts").join(format!("{rom}.txt"))
    }

    /// Why this ROM isn't worth trying again for a clip this long from these
    /// files, if it isn't.
    pub fn verdict(&self, rom: &str, seconds: u32, fingerprint: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.verdict_file(rom)).ok()?;
        let get = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                .map(str::trim)
        };
        let tried: u32 = get("seconds")?.parse().ok()?;
        (tried >= seconds && get("fingerprint")? == fingerprint)
            .then(|| get("reason").unwrap_or("gave nothing").to_string())
    }

    pub fn set_verdict(
        &self,
        rom: &str,
        seconds: u32,
        fingerprint: &str,
        reason: &str,
    ) -> Result<()> {
        let reason = reason.replace(['\r', '\n'], " ");
        std::fs::write(
            self.verdict_file(rom),
            format!("seconds={seconds}\nfingerprint={fingerprint}\nreason={reason}\n"),
        )?;
        Ok(())
    }

    pub fn clear_verdict(&self, rom: &str) {
        let _ = std::fs::remove_file(self.verdict_file(rom));
    }
}

/// What was installed for a table, to tell later whether its source changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    /// [`record`]'s source id when it was installed.
    pub source: String,
    /// What the music is (\"ROM recording\", \"PuP pack music …\"); empty in
    /// manifests from before 0.3.
    pub what: String,
    /// Size and modified time of the file installed: a file replaced by
    /// hand since is left alone.
    pub file: (u64, u64),
}

/// What a cached clip is of, from the file beside it.
pub fn clip_what(clip: &Path) -> Option<String> {
    let t = std::fs::read_to_string(clip.with_extension("what")).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Remembers what a cached clip is of (removed with it by
/// [`Cache::remove_clips`]).
pub fn set_clip_what(clip: &Path, what: &str) {
    if !what.is_empty() {
        let _ = std::fs::write(clip.with_extension("what"), what.replace(['\r', '\n'], " "));
    }
}

/// Size and modified time (seconds) of a file.
pub fn stamp(p: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(p).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((m.len(), mtime))
}

impl Cache {
    /// Per table: the same GameName under two emulators is two tables.
    fn installed_file(&self, media_dir: &Path, game: &str) -> PathBuf {
        let h: String = Sha1::digest(format!("{}\n{game}", media_dir.display()).as_bytes())
            .iter()
            .take(10)
            .map(|b| format!("{b:02x}"))
            .collect();
        self.dir.join("installed").join(format!("{h}.txt"))
    }

    pub fn installed(&self, media_dir: &Path, game: &str) -> Option<Installed> {
        let text = std::fs::read_to_string(self.installed_file(media_dir, game)).ok()?;
        let get = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
                .map(str::to_string)
        };
        Some(Installed {
            source: get("source")?,
            what: get("what").unwrap_or_default(),
            file: (get("size")?.parse().ok()?, get("mtime")?.parse().ok()?),
        })
    }

    /// Remembers that `file` was installed for `game` from `source`.
    pub fn set_installed(
        &self,
        media_dir: &Path,
        game: &str,
        source: &str,
        what: &str,
        file: &Path,
    ) {
        let Some((size, mtime)) = stamp(file) else {
            return;
        };
        let p = self.installed_file(media_dir, game);
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&self.dir));
        let line = |v: &str| v.replace(['\r', '\n'], " ");
        if let Err(e) = std::fs::write(
            &p,
            format!(
                "game={}\nsource={}\nwhat={}\nsize={size}\nmtime={mtime}\n",
                line(game),
                line(source),
                line(what)
            ),
        ) {
            log::warn!("{game}: couldn't remember what was installed: {e}");
        }
    }

    fn pin_file(&self, media_dir: &Path, game: &str) -> PathBuf {
        let mut p = self.installed_file(media_dir, game);
        p.set_extension("pin");
        p
    }

    /// The music source chosen by hand for a table ([`crate::sources::Choice::id`]).
    pub fn pin(&self, media_dir: &Path, game: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.pin_file(media_dir, game)).ok()?;
        let id = text.lines().find_map(|l| l.strip_prefix("source="))?;
        (!id.is_empty()).then(|| id.to_string())
    }

    /// Chooses a table's music source by hand, or (None) goes back to
    /// finding it by itself.
    pub fn set_pin(&self, media_dir: &Path, game: &str, id: Option<&str>) -> std::io::Result<()> {
        let p = self.pin_file(media_dir, game);
        match id {
            Some(id) => {
                std::fs::create_dir_all(p.parent().unwrap_or(&self.dir))?;
                let line = |v: &str| v.replace(['\r', '\n'], " ");
                std::fs::write(&p, format!("game={}\nsource={}\n", line(game), line(id)))
            }
            None => match std::fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }

    /// Whether `file` is a copy of a clip this tool made for `key` (a ROM or
    /// table key), with any settings or recorder version.
    pub fn is_clip_of(&self, key: &str, file: &Path) -> bool {
        let Ok(len) = std::fs::metadata(file).map(|m| m.len()) else {
            return false;
        };
        let Ok(dir) = std::fs::read_dir(self.dir.join("clips")) else {
            return false;
        };
        let key = key.to_ascii_lowercase();
        let mut bytes: Option<Vec<u8>> = None;
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            let ours = name
                .strip_prefix(&key)
                .is_some_and(|r| r.starts_with('-') || r.starts_with('.'));
            if !ours || e.metadata().map(|m| m.len()).ok() != Some(len) {
                continue;
            }
            let mine = match &bytes {
                Some(b) => b,
                None => match std::fs::read(file) {
                    Ok(b) => bytes.insert(b),
                    Err(_) => return false,
                },
            };
            if std::fs::read(e.path()).is_ok_and(|c| &c == mine) {
                return true;
            }
        }
        false
    }
}

/// A file's size and modified time as `size:mtime`, for a source id (no
/// path: the same zip found through another folder is the same zip).
pub fn stamp_id(p: &Path) -> String {
    stamp(p).map_or_else(String::new, |(len, t)| format!("{len}:{t}"))
}

/// A ROM zip's [`stamp_id`] with a digest of what's in it (`size:mtime:digest`;
/// no digest when it can't be read as a zip). From the zip's directory (each
/// file's name, size and CRC), so a set of gigabytes isn't read through.
pub fn zip_id(zip: &Path) -> String {
    let stamp = stamp_id(zip);
    match zip_contents(zip) {
        Ok(h) if !stamp.is_empty() => format!("{stamp}:{h}"),
        _ => stamp,
    }
}

fn zip_contents(zip: &Path) -> Result<String> {
    let mut a = zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(zip)?))?;
    let mut files = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        let f = a.by_index_raw(i)?;
        files.push(format!(
            "{}:{}:{:08x}",
            f.name()?.to_ascii_lowercase(),
            f.size(),
            f.crc32()
        ));
    }
    files.sort();
    Ok(Sha1::digest(files.join("\n").as_bytes())
        .iter()
        .take(10)
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Whether two source ids (`kind:size:mtime[:rest]`) name the same files.
/// ROM zips whose contents are known ([`zip_id`]) are the same when those
/// are, whatever their dates. Otherwise times may differ by a FAT file system's 2 s, or by exactly an hour (FAT
/// keeps local time, so daylight saving moves it).
pub fn same_source(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let split = |s: &str| -> Option<(String, String, u64, String)> {
        let mut p = s.splitn(4, ':');
        let kind = p.next()?.to_string();
        let size = p.next()?.to_string();
        let t = p.next()?.parse().ok()?;
        Some((kind, size, t, p.next().unwrap_or_default().to_string()))
    };
    match (split(a), split(b)) {
        (Some((k1, s1, t1, r1)), Some((k2, s2, t2, r2))) => {
            let rom = k1 == "rom" && k2 == "rom";
            if rom && !r1.is_empty() && !r2.is_empty() {
                return r1 == r2;
            }
            // An id from before 0.4.4 has no contents: size and time only.
            let rest = rom || r1 == r2;
            let d = t1.abs_diff(t2);
            k1 == k2 && s1 == s2 && rest && (d <= 2 || d.abs_diff(3600) <= 2)
        }
        _ => false,
    }
}

fn describe(p: &Path) -> String {
    match std::fs::metadata(p) {
        Ok(m) => {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{}:{}:{mtime}", p.display(), m.len())
        }
        Err(_) => format!("{}:-", p.display()),
    }
}

/// The ROM zip (size and date) and how many zips sit beside it: changes
/// when the zip is replaced or a parent set is added.
/// Bumped when the recorder learns new ways to get a ROM playing, so old
/// "no music" verdicts are tried again.
const RECORDER_VERSION: u32 = 7;

/// Bumped when clips recorded before it can't be trusted (v2: static
/// from an idle sound board is no longer taken for music; v3: a short
/// start jingle is no longer taken for the music).
const CLIP_VERSION: u32 = 5;

/// The cache name for music taken from a table's own files (no ROM, or a
/// ROM zip missing): `vpx-<file stem>-<hash of its path>`.
pub fn table_key(table: &Path) -> String {
    let stem: String = table
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let path = table.to_string_lossy().to_ascii_lowercase();
    let h = Sha1::digest(path.as_bytes());
    let hex: String = h.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("vpx-{stem}-{hex}")
}

/// The table file (size and date), what it has to look in, and the
/// recorder version: a "nothing found" verdict holds while these do.
pub fn table_fingerprint(table: &Path, sources: &str) -> String {
    // Its sidecar script too, when it has one: VPX runs that instead.
    let side = crate::vpx::sidecar(table)
        .map(|s| format!(";{}", describe(&s)))
        .unwrap_or_default();
    let h =
        Sha1::digest(format!("{}{side};{sources};v{RECORDER_VERSION}", describe(table)).as_bytes());
    h.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn fingerprint(zip: &Path, nvram: Option<&Path>) -> String {
    let siblings = zip
        .parent()
        .and_then(|d| std::fs::read_dir(d).ok())
        .map(|r| {
            r.flatten()
                .filter(|e| {
                    e.path()
                        .extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("zip"))
                })
                .count()
        })
        .unwrap_or(0);
    let nv = nvram.map(describe).unwrap_or_default();
    let hash =
        Sha1::digest(format!("{};{siblings};{nv};v{RECORDER_VERSION}", describe(zip)).as_bytes());
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_needs_same_files_and_no_longer_clip() {
        let dir = tempfile::tempdir().unwrap();
        let c = Cache::open(Some(dir.path())).unwrap();
        assert!(c.verdict("tz_92", 30, "abc").is_none());
        c.set_verdict("tz_92", 30, "abc", "silent").unwrap();
        assert_eq!(c.verdict("tz_92", 30, "abc").as_deref(), Some("silent"));
        assert_eq!(c.verdict("tz_92", 20, "abc").as_deref(), Some("silent"));
        assert!(c.verdict("tz_92", 45, "abc").is_none());
        assert!(c.verdict("tz_92", 30, "def").is_none());
        c.clear_verdict("tz_92");
        assert!(c.verdict("tz_92", 30, "abc").is_none());
    }

    #[test]
    fn fingerprint_changes_with_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("a.zip");
        std::fs::write(&zip, b"1").unwrap();
        let one = fingerprint(&zip, None);
        assert_eq!(one, fingerprint(&zip, None));
        let nv = dir.path().join("a.nv");
        std::fs::write(&nv, b"1").unwrap();
        assert_ne!(
            one,
            fingerprint(&zip, Some(&nv)),
            "an nvram appearing counts"
        );
        std::fs::write(dir.path().join("parent.zip"), b"1").unwrap();
        assert_ne!(one, fingerprint(&zip, None));
    }

    #[test]
    fn old_clips_are_ignored_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let c = Cache::open(Some(dir.path())).unwrap();
        let clips = dir.path().join("clips");
        // A clip from before the static guard: never reused.
        std::fs::write(clips.join("diner_l4-30s.ogg"), [0u8; 2048]).unwrap();
        assert!(c
            .clip("diner_l4", 30, &crate::capture::Finish::default(), "ogg")
            .is_none());
        std::fs::write(
            c.clip_stem("diner_l4", 30, &crate::capture::Finish::default())
                .with_extension("mp3"),
            [0u8; 2048],
        )
        .unwrap();
        std::fs::write(clips.join("diner_l3-30s.ogg"), [0u8; 2048]).unwrap();
        std::fs::write(clips.join("diner_l4-45s.ogg"), [0u8; 2048]).unwrap();
        c.remove_clips("diner_l4", 30);
        let mut left: Vec<_> = std::fs::read_dir(&clips)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["diner_l3-30s.ogg", "diner_l4-45s.ogg"]);
    }

    #[test]
    fn clip_lookup_wants_the_format_and_a_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let c = Cache::open(Some(dir.path())).unwrap();
        assert!(c
            .clip("afm", 30, &crate::capture::Finish::default(), "mp3")
            .is_none());
        std::fs::write(
            c.clip_stem("afm", 30, &crate::capture::Finish::default())
                .with_extension("wav"),
            [0u8; 2048],
        )
        .unwrap();
        assert!(
            c.clip("afm", 30, &crate::capture::Finish::default(), "mp3")
                .is_none(),
            "a WAV doesn't stand in for an MP3"
        );
        std::fs::write(
            c.clip_stem("afm", 30, &crate::capture::Finish::default())
                .with_extension("mp3"),
            b"x",
        )
        .unwrap();
        assert!(
            c.clip("afm", 30, &crate::capture::Finish::default(), "mp3")
                .is_none(),
            "an empty leftover isn't a clip"
        );
        std::fs::write(
            c.clip_stem("afm", 30, &crate::capture::Finish::default())
                .with_extension("mp3"),
            [0u8; 2048],
        )
        .unwrap();
        assert_eq!(
            c.clip("afm", 30, &crate::capture::Finish::default(), "mp3")
                .unwrap()
                .extension()
                .unwrap(),
            "mp3"
        );
        assert_eq!(
            c.clip("afm", 30, &crate::capture::Finish::default(), "wav")
                .unwrap()
                .extension()
                .unwrap(),
            "wav"
        );
    }

    #[test]
    fn source_ids_allow_fat_time_shifts() {
        use super::same_source;
        assert!(same_source("rom:10:1000", "rom:10:1000"));
        assert!(same_source("rom:10:1000", "rom:10:1002"));
        assert!(same_source("rom:10:1000", "rom:10:4600"));
        assert!(!same_source("rom:10:1000", "rom:10:2000"));
        assert!(!same_source("rom:10:1000", "rom:11:1000"));
        assert!(!same_source("table:10:1000:ab", "table:10:1000:cd"));
        assert!(!same_source("rom:10:1000", "table:10:1000"));
        // Contents known on both sides: they decide.
        assert!(same_source("rom:10:1000:ab", "rom:12:9000:ab"));
        assert!(!same_source("rom:10:1000:ab", "rom:10:1000:cd"));
        // Known on one side only (remembered by an older version).
        assert!(same_source("rom:10:1000", "rom:10:1000:ab"));
        assert!(!same_source("rom:10:1000", "rom:10:9000:ab"));
    }

    #[test]
    fn zip_ids_follow_the_contents() {
        use super::{same_source, zip_id};
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, files: &[(&str, &[u8])]| {
            let p = dir.path().join(name);
            let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
            for (n, data) in files {
                z.start_file(*n, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(data).unwrap();
            }
            z.finish().unwrap();
            format!("rom:{}", zip_id(&p))
        };
        let a = make("a.zip", &[("cpu.rom", b"one"), ("dsp.rom", b"two")]);
        let same = make("b.zip", &[("DSP.rom", b"two"), ("cpu.rom", b"one")]);
        let other = make("c.zip", &[("cpu.rom", b"one"), ("dsp.rom", b"new")]);
        assert_eq!(a.split(':').count(), 4);
        assert!(same_source(&a, &same));
        assert!(!same_source(&a, &other));
        let bad = dir.path().join("bad.zip");
        std::fs::write(&bad, b"zip").unwrap();
        assert_eq!(zip_id(&bad).split(':').count(), 2);
    }

    #[test]
    fn pins_are_per_table() {
        let dir = tempfile::tempdir().unwrap();
        let c = Cache::open(Some(dir.path())).unwrap();
        let (m1, m2) = (Path::new("C:/media/vpx"), Path::new("C:/media/fx3"));
        assert_eq!(c.pin(m1, "Tron"), None);
        c.set_pin(m1, "Tron", Some("file:theme.mp3:123")).unwrap();
        assert_eq!(c.pin(m1, "Tron").as_deref(), Some("file:theme.mp3:123"));
        assert_eq!(c.pin(m2, "Tron"), None);
        c.set_pin(m1, "Tron", None).unwrap();
        c.set_pin(m1, "Tron", None).unwrap();
        assert_eq!(c.pin(m1, "Tron"), None);
    }

    #[test]
    fn manifest_keeps_what_and_reads_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let c = Cache::open(Some(dir.path())).unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir_all(&media).unwrap();
        let f = media.join("Tron.mp3");
        std::fs::write(&f, [1u8; 2048]).unwrap();
        c.set_installed(&media, "Tron", "rom:1:2", "PuP pack music\nx.mp4", &f);
        let got = c.installed(&media, "Tron").unwrap();
        assert_eq!(got.what, "PuP pack music x.mp4");
        assert_eq!(got.source, "rom:1:2");
        assert_eq!(Some(got.file), stamp(&f));
        // Written by 0.2: no what= line.
        let p = c.installed_file(&media, "Tron");
        std::fs::write(&p, "game=Tron\nsource=rom:1:2\nsize=1\nmtime=2\n").unwrap();
        let old = c.installed(&media, "Tron").unwrap();
        assert_eq!((old.what.as_str(), old.file), ("", (1, 2)));

        let clip = dir.path().join("tron-30s-v5.mp3");
        assert_eq!(clip_what(&clip), None);
        set_clip_what(&clip, "altsound music a.ogg");
        assert_eq!(clip_what(&clip).as_deref(), Some("altsound music a.ogg"));
    }
}

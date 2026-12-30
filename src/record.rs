//! Deciding what to record, running one worker process per ROM, and putting
//! the results in place as Popper Audio media. One process per recording
//! (VRTableManager's `RomAudioBatch` does the same) because libpinmame is a
//! single instance per process, and a ROM that hangs or crashes the emulator
//! then takes down only its own process.

use crate::encode::{self, Format};
use crate::popper::{self, Db, Emulator, Game};
use crate::state::{self, Cache};
use crate::{backup, capture, pinmame, sources, vpmu, vpx, wav};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Worker exit codes; anything else (a crash, a kill) counts as failed.
pub const EXIT_RECORDED: i32 = 0;
/// Ran its whole time (or stopped by itself) and gave no music: a verdict.
pub const EXIT_NOTHING: i32 = 10;
/// Nothing this time (too slow, an error): tried again next run.
pub const EXIT_FAILED: i32 = 11;
/// PinMAME wouldn't start it (missing ROM or parent set): a verdict until
/// the ROM files change.
pub const EXIT_NOT_STARTED: i32 = 12;

#[derive(Debug, Clone)]
pub enum Status {
    HasAudio(PathBuf),
    NoMediaDir,
    /// No ROM in Popper's ROM field nor the script: an original or EM table.
    NoRom,
    RomZipMissing(String),
    Verdict(String),
    /// A clip of its ROM is already recorded: only needs copying in.
    Cached(PathBuf),
    Todo,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub game: Game,
    pub emu: Emulator,
    pub table: Option<PathBuf>,
    pub rom: Option<String>,
    pub rom_zip: Option<PathBuf>,
    pub rom_dirs: Vec<PathBuf>,
    /// Set when the music is to come from the table's own files (no ROM,
    /// or no ROM zip): the cache name for it.
    pub source_key: Option<String>,
    /// Said along with the status (why there's no ROM recording).
    pub note: Option<String>,
    pub status: Status,
    /// Its Audio media is to be replaced (Replace, or its source changed).
    pub replace: bool,
    /// The Audio media it has, while it's planned to be re-recorded because
    /// what it came from changed (see [`Options::changed`]).
    pub existing: Option<PathBuf>,
    /// The music source chosen for it by hand ([`sources::Choice::id`]):
    /// used ahead of its ROM and of the sources found by themselves.
    pub pin: Option<String>,
    /// Its table runs on VPMU (SPIKE 2, Chicago Gaming, Pedretti): recorded
    /// with VPMU's emulator, not PinMAME's (see [`crate::vpmu`]).
    pub vpmu: bool,
    /// On VPMU with a system script the plugin holds (SPIKE 2, Pulp
    /// Fiction): coin and Start from [`vpmu::cabinet`], and Guided Setup
    /// from a blank NVRAM.
    pub vpmu_builtin: bool,
}

impl Entry {
    /// Whether this table's music comes from its files, not its ROM.
    pub fn from_table(&self) -> bool {
        self.rom_zip.is_none() && self.source_key.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub seconds: u32,
    /// Levelling and fades of each clip.
    pub finish: capture::Finish,
    pub format: Format,
    pub force: bool,
    pub retry: bool,
    /// Record again even where a clip is cached (with these settings).
    pub reclip: bool,
    /// Also re-record tables with audio whose ROM zip or table changed
    /// since that audio was installed.
    pub changed: bool,
    pub include_hidden: bool,
    pub games: Vec<String>,
    pub extra_rom_dirs: Vec<PathBuf>,
    pub vpx_dir: Option<PathBuf>,
    /// Popper's folder (for PuP packs in its PUPVideos).
    pub popper_dir: Option<PathBuf>,
}

pub const DEFAULT_VPX_DIR: &str = r"C:\vPinball\VisualPinball";

/// Where Visual Pinball itself is: `--vpx`, Popper's launch folder for the
/// emulator, the parent of its Tables folder, or the default.
pub fn vpx_dirs(emu: &Emulator, explicit: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    out.extend(explicit.map(Path::to_path_buf));
    out.extend(emu.launch_dir.clone());
    out.extend(
        emu.games_dir
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf),
    );
    out.push(PathBuf::from(DEFAULT_VPX_DIR));
    dedupe(out)
}

fn dedupe(v: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in v {
        if !out
            .iter()
            .any(|q| q.as_os_str().eq_ignore_ascii_case(p.as_os_str()))
        {
            out.push(p);
        }
    }
    out
}

/// The folders searched for `<rom>.zip`: `--rom-dir`, the table's own
/// `pinmame\roms` (VPX 10.8.1+ layout), Popper's DirRoms, and VPinMAME's
/// roms folder beside Visual Pinball.
pub fn rom_dirs(emu: &Emulator, table: Option<&Path>, opts: &Options) -> Vec<PathBuf> {
    let mut out = opts.extra_rom_dirs.clone();
    out.extend(
        table
            .and_then(Path::parent)
            .map(|d| d.join("pinmame").join("roms")),
    );
    out.extend(emu.roms_dir.clone());
    for vp in vpx_dirs(emu, opts.vpx_dir.as_deref()) {
        out.push(vp.join("VPinMAME").join("roms"));
    }
    dedupe(out)
}

/// Why a SPIKE 2 (or Pulp Fiction) machine has no recording. A new one sits
/// in its setup screens, silent but for a beep at Start, until they've been
/// gone through once in VPX; its NVRAM changes then, so it's tried again.
const NO_MUSIC_VPMU: &str = "the ROM gave no music (if this machine is new, start the table in VPX, finish its setup screens, check that a game starts, and quit)";

/// The file names a libpinmame DLL goes by.
pub const PINMAME_NAMES: &[&str] = &[
    "pinmame64.dll",
    "libpinmame64.dll",
    "libpinmame.dll",
    "pinmame.dll",
];

/// libpinmame: `--pinmame-dll`, else VPX's own plugin (10.8.1+), else one
/// beside this exe, else the official build downloaded earlier into
/// `<data>\pinmame` (see [`crate::pinmame_download`]). (VPinMAME64.dll, the
/// COM server, is not libpinmame.)
pub fn find_pinmame(
    explicit: Option<&Path>,
    emus: &[Emulator],
    vpx_dir: Option<&Path>,
    data_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| p.to_path_buf());
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for emu in emus.iter().filter(|e| e.is_visual_pinball()) {
        for vp in vpx_dirs(emu, vpx_dir) {
            dirs.push(vp.join("plugins").join("pinmame"));
        }
    }
    dirs.push(
        PathBuf::from(DEFAULT_VPX_DIR)
            .join("plugins")
            .join("pinmame"),
    );
    if let Some(d) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        dirs.push(d);
    }
    dedupe(dirs)
        .into_iter()
        .flat_map(|d| PINMAME_NAMES.iter().map(move |n| d.join(n)))
        .find(|p| p.is_file())
        .or_else(|| data_dir.and_then(crate::pinmame_download::installed))
}

/// VPMU's emulator (see [`vpmu::find_dll`]), looked for beside every
/// Visual Pinball Popper knows.
pub fn find_vpmu(emus: &[Emulator], vpx_dir: Option<&Path>) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for emu in emus.iter().filter(|e| e.is_visual_pinball()) {
        dirs.extend(vpx_dirs(emu, vpx_dir));
    }
    dirs.push(PathBuf::from(DEFAULT_VPX_DIR));
    vpmu::find_dll(&dedupe(dirs))
}

fn table_path(emu: &Emulator, game: &Game) -> Option<PathBuf> {
    let file = Path::new(&game.file_name);
    let mut p = if file.is_absolute() {
        file.to_path_buf()
    } else {
        emu.games_dir.as_ref()?.join(file)
    };
    if p.extension().is_none() {
        p.set_extension(emu.default_ext());
    }
    Some(p)
}

/// Every Visual Pinball table and what would happen to it.
pub fn plan(db: &Db, cache: &Cache, opts: &Options) -> Result<Vec<Entry>> {
    let emus = db.emulators()?;
    // A filter names a table by GameName or display name, whole or without
    // its "(Maker Year)" tail, or by ROM name (Popper's, else the script's).
    let base = |n: &str| n.split(" (").next().unwrap_or(n).trim().to_string();
    let by_name = |g: &Game| {
        opts.games.iter().any(|w| {
            [g.name.as_str(), g.display.as_str()].iter().any(|n| {
                let w = w.trim();
                w.eq_ignore_ascii_case(n)
                        || w.eq_ignore_ascii_case(&base(n))
                        // Part of the name ("No Fear" for "No Fear -
                        // Dangerous Sports (Williams 1995)").
                        || (w.chars().count() >= 3
                            && n.to_lowercase().contains(&w.to_lowercase()))
            }) || g.rom.as_deref().is_some_and(|r| w.eq_ignore_ascii_case(r))
        })
    };
    let mut out = Vec::new();
    for game in db.games(opts.include_hidden)? {
        let name_hit = opts.games.is_empty() || by_name(&game);
        let Some(emu) = emus
            .iter()
            .find(|e| e.id == game.emu_id && e.is_visual_pinball())
        else {
            continue;
        };
        let table = table_path(emu, &game);
        if !name_hit {
            let rom = table
                .as_deref()
                .filter(|t| t.is_file())
                .and_then(|t| vpx::read_script(t).ok())
                .and_then(|s| script_rom(&s));
            if !rom.is_some_and(|r| opts.games.iter().any(|w| w.eq_ignore_ascii_case(&r))) {
                continue;
            }
        }
        let mut entry = Entry {
            game: game.clone(),
            emu: emu.clone(),
            table: table.clone(),
            rom: None,
            rom_zip: None,
            rom_dirs: Vec::new(),
            source_key: None,
            note: None,
            status: Status::Todo,
            replace: opts.force,
            existing: None,
            pin: None,
            vpmu: false,
            vpmu_builtin: false,
        };
        let Some(media) = emu.media_dir.as_deref() else {
            entry.status = Status::NoMediaDir;
            out.push(entry);
            continue;
        };
        entry.pin = cache.pin(media, &game.name);
        let script = table.as_deref().filter(|t| t.is_file()).and_then(|t| {
            vpx::read_script(t)
                .map_err(|e| log::debug!("{}: {e:#}", t.display()))
                .ok()
        });
        entry.vpmu = script.as_deref().is_some_and(vpmu::is_vpmu_script);
        // Popper's ROM field is often empty: the script names it then
        // (also for tables that already have audio, so the list shows it).
        // A VPMU table's script is trusted first: its set was named by
        // vpmu-patcher, while Popper's may still be the old PinMAME set.
        let script_rom = script.as_deref().and_then(script_rom);
        entry.rom = if entry.vpmu {
            script_rom.or_else(|| game.rom.clone())
        } else {
            game.rom.clone().or(script_rom)
        };
        // By its set too: a script that can run on another emulator as well
        // names that one's system script (Dungeons & Dragons).
        entry.vpmu_builtin = script.as_deref().is_some_and(vpmu::uses_builtin_script)
            || entry.vpmu
                && entry
                    .rom
                    .as_deref()
                    .is_some_and(|r| vpmu::cabinet(r).is_some());
        if !opts.force {
            if let Some(found) = popper::existing_audio(media, &game.name) {
                if opts.changed {
                    // Planned as if it had none; settled below.
                    entry.existing = Some(found);
                } else {
                    entry.status = Status::HasAudio(found);
                    out.push(entry);
                    continue;
                }
            }
        }
        let Some(rom) = entry.rom.clone() else {
            entry.status = Status::NoRom;
            from_table(&mut entry, script.as_deref(), cache, opts);
            out.push(entry);
            continue;
        };
        entry.rom_dirs = rom_dirs(emu, table.as_deref(), opts);
        entry.rom_zip = entry
            .rom_dirs
            .iter()
            .map(|d| d.join(format!("{rom}.zip")))
            .find(|p| p.is_file());
        let Some(zip) = entry.rom_zip.clone() else {
            entry.status = Status::RomZipMissing(rom.clone());
            if from_table(&mut entry, script.as_deref(), cache, opts) {
                entry.note = Some(format!("{rom}.zip not found"));
            }
            out.push(entry);
            continue;
        };
        // The table's own music, kept when its ROM gave none.
        let own = table.as_deref().and_then(|t| {
            cache
                .clip(
                    &state::table_key(t),
                    opts.seconds,
                    &opts.finish,
                    opts.format.ext(),
                )
                .filter(|c| !older_than(c, t))
        });
        // A clip from before the zip was last changed is of the old ROM.
        let rom_clip = cache
            .clip(&rom, opts.seconds, &opts.finish, opts.format.ext())
            .filter(|c| !older_than(c, &zip));
        if let Some(clip) = rom_clip.or(own).filter(|_| !opts.reclip) {
            entry.status = Status::Cached(clip);
        } else if let Some(why) = cache
            .verdict(
                &rom,
                opts.seconds,
                &rom_fingerprint(
                    &zip,
                    find_nvram(&rom, &entry.rom_dirs).as_deref(),
                    &entry,
                    script.as_deref(),
                    opts,
                ),
            )
            .filter(|_| !opts.retry)
        {
            entry.status = Status::Verdict(why);
        }
        out.push(entry);
    }
    for e in out.iter_mut() {
        // A choice whose file is gone is passed over (and kept, should the
        // file come back).
        if let Some(id) = e.pin.clone() {
            if !choices(e, opts).iter().any(|c| c.id == id) {
                log::debug!(
                    "{}: the music chosen for it ({id}) isn't there",
                    e.game.display
                );
                e.pin = None;
                e.note = Some("the music chosen for it isn't there any more".into());
            }
        }
        if opts.changed {
            settle_existing(e, cache, opts);
        }
        // Music chosen by hand is taken again (a cached clip or a verdict
        // is of its ROM or of the sources found by themselves).
        let table = e.table.as_deref().is_some_and(Path::is_file);
        if e.pin.is_some()
            && table
            && matches!(
                e.status,
                Status::Cached(_) | Status::Verdict(_) | Status::NoRom | Status::RomZipMissing(_)
            )
        {
            e.status = Status::Todo;
        }
    }
    Ok(out)
}

/// Whether `a` was last modified before `b`.
fn older_than(a: &Path, b: &Path) -> bool {
    let t = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    // A table's sidecar script counts as part of it.
    let side = vpx::sidecar(b).and_then(|s| t(&s));
    matches!((t(a), t(b).max(side)), (Some(x), Some(y)) if x < y)
}

/// What a table's music came from, as it is now: its ROM zip, or (for music
/// from its own files) the table and the music sources found with it. Sizes
/// and times (and what a ROM zip holds), no paths (see [`state::same_source`]).
pub fn source_id(e: &Entry, opts: &Options) -> String {
    use sha1::{Digest, Sha1};
    if let Some(id) = &e.pin {
        return format!("pick:{id}");
    }
    if let Some(zip) = &e.rom_zip {
        return format!("rom:{}", state::zip_id(zip));
    }
    let Some(t) = e.table.as_deref().filter(|t| t.is_file()) else {
        return String::new();
    };
    let script = vpx::read_script(t).ok();
    let dirs = vpx_dirs(&e.emu, opts.vpx_dir.as_deref());
    let found = source_table(e, t, script.as_deref(), &dirs, opts);
    // The sources used by themselves, by name and size (no paths: a moved
    // tables or PuP folder is the same music).
    let ids: Vec<String> = sources::list(&found)
        .into_iter()
        .filter(|c| c.usual)
        .map(|c| c.id)
        .collect();
    let h: String = Sha1::digest(ids.join(";").as_bytes())
        .iter()
        .take(10)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("table:{}:{h}", state::stamp_id(t))
}

/// A table that has audio stays "has audio" unless what that audio came
/// from changed since this tool installed it, and the file is still the one
/// it installed. Audio from before this was remembered counts as this
/// tool's only when it's a copy of one of its clips.
fn settle_existing(e: &mut Entry, cache: &Cache, opts: &Options) {
    let Some(found) = e.existing.take() else {
        return;
    };
    // Only what can be recorded again counts: a verdict is of the files as
    // they are now, and a ROM zip gone missing isn't a reason to swap a ROM
    // recording for the table's own music.
    let recordable = matches!(e.status, Status::Todo | Status::Cached(_))
        && (e.rom.is_none() || e.rom_zip.is_some());
    let media = e.emu.media_dir.clone();
    let (Some(media), true) = (media, recordable) else {
        e.status = Status::HasAudio(found);
        return;
    };
    let now = source_id(e, opts);
    let changed = match cache.installed(&media, &e.game.name) {
        Some(was) => {
            // Music chosen by hand stays until it's chosen again (or the
            // choice is forgotten, which records what it came from).
            let picked = was.source.starts_with("pick:") && e.pin.is_none();
            let ours = state::stamp(&found).is_some_and(|s| s == was.file);
            let same = state::same_source(&was.source, &now);
            if same && ours && was.source.starts_with("rom:") && was.source != now {
                // Remembered by an older version (no contents), or the zip
                // has a new date: kept up to date for the next comparison.
                cache.set_installed(&media, &e.game.name, &now, &was.what, &found);
            }
            !picked && !now.is_empty() && !same && ours
        }
        None => {
            let of_rom = e.rom.iter().any(|r| cache.is_clip_of(r, &found));
            let ours = of_rom
                || e.table
                    .as_deref()
                    .is_some_and(|t| cache.is_clip_of(&state::table_key(t), &found));
            // A copy of a clip made before the zip last changed (Windows
            // keeps the clip's time on a copy) is of the old ROM.
            let stale = ours && e.rom_zip.as_deref().is_some_and(|z| older_than(&found, z));
            if ours && !stale && !now.is_empty() {
                let what = if of_rom { ROM_RECORDING } else { "" };
                cache.set_installed(&media, &e.game.name, &now, what, &found);
            }
            stale
        }
    };
    if !changed {
        e.status = Status::HasAudio(found);
        return;
    }
    e.replace = true;
    e.existing = Some(found);
    e.note = Some("its ROM or table changed since its audio was made".into());
    // A cached clip is of the old files.
    e.status = Status::Todo;
}

/// What this tool remembers installing for a table, while its Audio media
/// is still that file (None for audio from elsewhere, or replaced since).
pub fn installed_info(cache: &Cache, e: &Entry) -> Option<state::Installed> {
    let media = e.emu.media_dir.as_deref()?;
    let file = match &e.status {
        Status::HasAudio(p) => Some(p),
        _ => e.existing.as_ref(),
    }?;
    let was = cache.installed(media, &e.game.name)?;
    (state::stamp(file) == Some(was.file)).then_some(was)
}

/// Whether the audio a table has now was made by this tool from the table's
/// own files (altsound, a PuP pack...), not recorded from its ROM.
fn had_own_music(cache: &Cache, e: &Entry) -> bool {
    installed_info(cache, e).is_some_and(|was| !was.what.is_empty() && was.what != ROM_RECORDING)
}

/// Forgets the music chosen for a table: from the next recording on it's
/// found by itself. The audio it has stays, remembered as from its ROM or
/// its sources as they are now (so it doesn't count as changed).
pub fn forget_choice(cache: &Cache, e: &Entry, opts: &Options) -> Result<()> {
    let media = e
        .emu
        .media_dir
        .as_deref()
        .context("its emulator has no media folder in Popper")?;
    cache.set_pin(media, &e.game.name, None)?;
    // Only audio this tool installed (still the file it wrote) is
    // remembered again: a file put there by hand since stays the user's.
    let was = cache.installed(media, &e.game.name);
    let ours = |found: &Path| {
        was.as_ref()
            .is_some_and(|was| state::stamp(found) == Some(was.file))
    };
    if let Some(found) = popper::existing_audio(media, &e.game.name).filter(|f| ours(f)) {
        let mut e = e.clone();
        e.pin = None;
        let id = source_id(&e, opts);
        if !id.is_empty() {
            let what = was.map(|w| w.what).unwrap_or_default();
            cache.set_installed(media, &e.game.name, &id, &what, &found);
        }
    }
    Ok(())
}

/// The music sources found with a table, best first, for choosing by hand.
pub fn choices(e: &Entry, opts: &Options) -> Vec<sources::Choice> {
    let Some(t) = e.table.as_deref().filter(|t| t.is_file()) else {
        return Vec::new();
    };
    let script = vpx::read_script(t).ok();
    let dirs = vpx_dirs(&e.emu, opts.vpx_dir.as_deref());
    sources::list(&source_table(e, t, script.as_deref(), &dirs, opts))
}

/// One of [`choices`], finished like a clip (cut, levelled, faded).
pub fn take_choice(
    e: &Entry,
    opts: &Options,
    ffmpeg: Option<&Path>,
    id: &str,
    tmp: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<sources::Found> {
    let t = e
        .table
        .as_deref()
        .filter(|t| t.is_file())
        .context("the table file isn't there")?;
    let script = vpx::read_script(t).ok();
    let dirs = vpx_dirs(&e.emu, opts.vpx_dir.as_deref());
    let table = source_table(e, t, script.as_deref(), &dirs, opts);
    sources::take(
        &table,
        id,
        ffmpeg,
        opts.seconds,
        &opts.finish,
        tmp,
        cancelled,
    )
}

/// Where a table's own files are looked for music.
fn source_table<'a>(
    e: &'a Entry,
    table: &'a Path,
    script: Option<&'a str>,
    dirs: &'a [PathBuf],
    opts: &'a Options,
) -> sources::Table<'a> {
    sources::Table {
        table,
        script,
        rom: e.rom.as_deref(),
        has_rom: e.vpmu || script.is_some_and(vpx::uses_pinmame),
        vpx_dirs: dirs,
        popper_dir: opts.popper_dir.as_deref(),
        game_zip: e.rom_zip.as_deref().filter(|_| e.vpmu),
    }
}

/// The ROM a table's script runs: for a VPMU table the set it hands to
/// VPMU's controller, else its `cGameName`.
fn script_rom(script: &str) -> Option<String> {
    Some(script)
        .filter(|s| vpmu::is_vpmu_script(s))
        .and_then(vpx::vpmu_set)
        .or_else(|| vpx::rom_name(script))
}

/// A SPIKE 2 machine's ball switches as known by title, for a table whose
/// script closes none of them itself (a switch it names may be in numbers
/// of its own).
fn fallback_balls(rom: &str, script: Option<&str>) -> &'static [i32] {
    let balls = vpmu::ball_switches(rom);
    let own = script.map(vpx::start_switches).unwrap_or_default();
    if own.iter().any(|sw| balls.contains(sw)) {
        return &[];
    }
    balls
}

/// What a ROM's "no music" verdict holds for: its zip, its nvram and the
/// music sources of its first table, so adding one (altsound, a PuP pack)
/// tries the ROM again.
fn rom_fingerprint(
    zip: &Path,
    nvram: Option<&Path>,
    e: &Entry,
    script: Option<&str>,
    opts: &Options,
) -> String {
    let mut base = state::fingerprint(zip, nvram);
    if e.vpmu {
        // Recorded with another emulator: an earlier verdict (PinMAME
        // didn't know the set) doesn't hold.
        base.push_str("+vpmu");
    }
    if e.vpmu_builtin {
        // Nor does one from before the machine's ball switches were known.
        let balls = e.rom.as_deref().map(|r| fallback_balls(r, script));
        if balls.is_some_and(|b| !b.is_empty()) {
            base.push_str("+balls");
        }
    }
    let Some(table) = e.table.as_deref().filter(|t| t.is_file()) else {
        return base;
    };
    let dirs = vpx_dirs(&e.emu, opts.vpx_dir.as_deref());
    let t = source_table(e, table, script, &dirs, opts);
    format!("{base}+{}", sources::fingerprint(&t))
}

/// What a "nothing in the table's files" verdict holds for: the table
/// file and every music source found for it.
fn table_fingerprint(e: &Entry, table: &Path, script: Option<&str>, opts: &Options) -> String {
    let dirs = vpx_dirs(&e.emu, opts.vpx_dir.as_deref());
    let t = source_table(e, table, script, &dirs, opts);
    state::table_fingerprint(table, &sources::fingerprint(&t))
}

/// A table without a usable ROM gets its music from its own files, if it
/// has a table file to look in (false when it hasn't).
fn from_table(entry: &mut Entry, script: Option<&str>, cache: &Cache, opts: &Options) -> bool {
    let Some(t) = entry.table.clone().filter(|t| t.is_file()) else {
        return false;
    };
    let key = state::table_key(&t);
    entry.status = if let Some(clip) = cache
        .clip(&key, opts.seconds, &opts.finish, opts.format.ext())
        .filter(|c| !opts.reclip && !older_than(c, &t))
    {
        Status::Cached(clip)
    } else if let Some(why) = cache
        .verdict(
            &key,
            opts.seconds,
            &table_fingerprint(entry, &t, script, opts),
        )
        .filter(|_| !opts.retry)
    {
        Status::Verdict(why)
    } else {
        Status::Todo
    };
    entry.source_key = Some(key);
    true
}

/// What will happen to a table, in words.
pub fn describe_entry(e: &Entry) -> String {
    let what = match &e.status {
        Status::Todo if e.pin.is_some() => "will use the music chosen for it".into(),
        Status::Todo if e.from_table() => "will look for music in the table's files".into(),
        Status::Cached(_) if e.from_table() => {
            "will copy the music found in its files earlier".into()
        }
        s => describe(s),
    };
    match &e.note {
        Some(n) => format!("{n}; {what}"),
        None => what,
    }
}

pub fn describe(s: &Status) -> String {
    match s {
        Status::HasAudio(p) => format!(
            "has audio ({})",
            p.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        ),
        Status::NoMediaDir => "emulator has no media folder in Popper".into(),
        Status::NoRom => "no ROM (original or EM table)".into(),
        Status::RomZipMissing(r) => format!("{r}.zip not found"),
        Status::Verdict(why) => format!("skipped: {why} last time (--retry to try again)"),
        Status::Cached(_) => "will copy the clip already recorded for its ROM".into(),
        Status::Todo => "will record".into(),
    }
}

/// The cabinet's own nvram for `rom`: VPinMAME keeps `nvram\<rom>.nv` beside
/// its `roms` folder.
pub fn find_nvram(rom: &str, rom_dirs: &[PathBuf]) -> Option<PathBuf> {
    rom_dirs
        .iter()
        .filter_map(|d| d.parent())
        .map(|d| d.join("nvram").join(format!("{rom}.nv")))
        .find(|p| p.is_file())
}

// ---- worker ---------------------------------------------------------------

pub struct WorkerArgs {
    pub rom: String,
    pub scratch: PathBuf,
    pub out: PathBuf,
    pub seconds: u32,
    pub finish: capture::Finish,
    pub dll: PathBuf,
    pub rom_dirs: Vec<PathBuf>,
    pub trough: Vec<i32>,
    /// The slow-boot timeline (the retry for a ROM that gave no music).
    pub slow: bool,
    /// Also write the whole recording here (diagnostics).
    pub raw: Option<PathBuf>,
    pub debug: pinmame::Debug,
    /// Start from a copy of this nvram file instead of a blank one.
    pub nvram: Option<PathBuf>,
    /// DIP switch banks to set (bank, value), as the table script does.
    pub dips: Vec<(i32, i64)>,
    /// The machine's coin and Start switches, from its core script.
    pub cabinet: pinmame::CabinetSwitches,
    /// Extra switch presses (diagnostics).
    pub presses: Vec<pinmame::Press>,
    /// Mechanisms the table script hands to PinMAME.
    pub mechs: Vec<crate::vpx::ScriptMech>,
    /// The script's `.HandleMechanics` value.
    pub handle_mechanics: Option<i32>,
}

/// The worker process: records one ROM into `out` as a WAV clip and
/// returns the exit code. The caller must end the process straight after
/// (see [`terminate`]): the emulator is still running.
pub fn worker_main(a: &WorkerArgs) -> i32 {
    // VPMU's machines boot Linux first: attract mode can take 30 s.
    let timeline = if a.slow || crate::vpmu::is_vpmu_dll(&a.dll) {
        capture::Timeline::SLOW
    } else {
        capture::Timeline::NORMAL
    };
    pinmame::set_debug(a.debug);
    pinmame::set_dips(a.dips.clone());
    pinmame::set_cabinet_switches(a.cabinet);
    pinmame::set_mechs(a.mechs.clone());
    if let Some(n) = a.handle_mechanics {
        pinmame::set_script_mechanics(n);
    }
    if a.cabinet.coin.is_some() || a.cabinet.start.is_some() {
        println!("cabinet switches: {:?}", a.cabinet);
    }
    pinmame::set_presses(a.presses.clone());
    let run = match pinmame::run(
        &a.dll,
        &a.scratch,
        &a.rom,
        &a.rom_dirs,
        &a.trough,
        timeline,
        a.seconds,
        a.nvram.as_deref(),
    ) {
        Ok(r) => r,
        Err(e) => {
            println!("{}: {e:#}", a.rom);
            return if e.downcast_ref::<pinmame::NotStarted>().is_some() {
                EXIT_NOT_STARTED
            } else {
                EXIT_FAILED
            };
        }
    };
    println!(
        "{}: {} sound command(s); loudest before Start {:.0}, after {:.0} (RMS)",
        a.rom,
        run.sound_commands,
        capture::loudest(&run.samples, run.channels, run.rate, None, run.start_sample),
        capture::loudest(&run.samples, run.channels, run.rate, run.start_sample, None),
    );
    println!(
        "{}: {}",
        a.rom,
        capture::describe_after_start(&run.samples, run.channels, run.rate, run.start_sample)
    );
    if let Some(raw) = &a.raw {
        let pcm = wav::Pcm {
            samples: run.samples.clone(),
            channels: run.channels as u16,
            rate: run.rate,
        };
        match wav::write(raw, &pcm) {
            Ok(()) => println!("{}: whole recording written to {}", a.rom, raw.display()),
            Err(e) => println!("{}: couldn't write {}: {e:#}", a.rom, raw.display()),
        }
    }
    let recorded = run.samples.len() as f64 / run.channels.max(1) as f64 / run.rate.max(1) as f64;
    if run.end == pinmame::RunEnd::Stopped && run.samples.is_empty() {
        // PinmameRun accepts the name, then the emulation ends while loading
        // the ROM files: a bad or incomplete ROM set.
        println!(
            "{}: PinMAME stopped before making any sound (bad or incomplete ROM set?)",
            a.rom
        );
        return EXIT_NOT_STARTED;
    }
    match capture::clip(
        &run.samples,
        run.channels,
        run.rate,
        run.start_sample,
        a.seconds,
        &a.finish,
    ) {
        Some(clip)
            if run.end == pinmame::RunEnd::Cut
                && cut_short(clip.len(), run.channels, run.rate, a.seconds)
                && capture::music_cut_off(
                    &run.samples,
                    run.channels,
                    run.rate,
                    run.start_sample,
                ) =>
        {
            // Fell behind real time before the clip was whole: a short clip
            // here says nothing about the music, so it is neither kept nor
            // taken for a start jingle (which would be remembered as "no
            // music"). A later run tries again.
            let secs = clip.len() as f64 / run.channels.max(1) as f64 / run.rate.max(1) as f64;
            println!(
                "{}: ran too slowly to finish ({secs:.1} s of music, {recorded:.1} s recorded); not remembered",
                a.rom
            );
            EXIT_FAILED
        }
        Some(clip) => {
            let pcm = wav::Pcm {
                samples: clip,
                channels: run.channels as u16,
                rate: run.rate,
            };
            match wav::write(&a.out, &pcm) {
                Ok(()) => {
                    let secs = pcm.samples.len() as f64
                        / run.channels.max(1) as f64
                        / run.rate.max(1) as f64;
                    println!("{}: kept {secs:.1} s of {recorded:.1} s recorded", a.rom);
                    EXIT_RECORDED
                }
                Err(e) => {
                    println!("{}: {e:#}", a.rom);
                    EXIT_FAILED
                }
            }
        }
        None if run.end == pinmame::RunEnd::Cut => {
            println!(
                "{}: ran too slowly to finish ({recorded:.1} s recorded); not remembered",
                a.rom
            );
            EXIT_FAILED
        }
        None => {
            println!(
                "{}: no music ({recorded:.1} s recorded, {:?})",
                a.rom, run.end
            );
            EXIT_NOTHING
        }
    }
}

/// Whether a clip of `len` interleaved samples is short of the `seconds`
/// asked for (a second of slack for where the music span ends).
fn cut_short(len: usize, channels: u32, rate: u32, seconds: u32) -> bool {
    let secs = len as f64 / channels.max(1) as f64 / rate.max(1) as f64;
    secs + 1.0 < capture::clamp_seconds(seconds) as f64
}

/// Ends this process at once with `code`, without unloading libpinmame
/// (whose game thread may still be running, or hung).
pub fn terminate(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        let _ = TerminateProcess(GetCurrentProcess(), code as u32);
    }
    std::process::exit(code)
}

// ---- orchestration --------------------------------------------------------

/// Where workers get their scratch folders. PinMAME needs an ASCII path, and
/// %TEMP% holds the user name, so fall back to %ProgramData% when it isn't.
fn work_dir() -> PathBuf {
    let tmp = std::env::temp_dir();
    if tmp.to_str().is_some_and(|s| s.is_ascii()) {
        return tmp;
    }
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .filter(|p| p.to_str().is_some_and(|s| s.is_ascii()))
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("vp-audio-extract")
}

/// Puts a worker in a job that's killed when this process ends (Ctrl-C, a
/// closed console), so no emulator is left running.
#[cfg(windows)]
pub(crate) fn kill_with_us(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;
    static JOB: OnceLock<Option<isize>> = OnceLock::new();
    let job = JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .ok()?;
        // Kept open for the life of the process: closing it kills the workers.
        Some(job.0 as isize)
    });
    if let Some(job) = *job {
        let h = HANDLE(child.as_raw_handle());
        if let Err(e) = unsafe { AssignProcessToJobObject(HANDLE(job as *mut std::ffi::c_void), h) }
        {
            log::debug!("couldn't tie the worker to this process: {e}");
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn kill_with_us(_child: &std::process::Child) {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Recorded,
    Nothing,
    NotStarted,
    Failed,
}

/// What looking in the tables' files came to.
struct Look {
    found: bool,
    /// Something couldn't be read: not a verdict.
    unread: bool,
    fingerprint: String,
    /// What the music found is ([`sources::Found::what`]).
    what: String,
}

struct Job {
    /// The ROM, or for music from table files the cache name.
    rom: String,
    /// None: the music comes from the table's files.
    zip: Option<PathBuf>,
    entries: Vec<Entry>,
}

#[derive(Default, Debug)]
pub struct Summary {
    pub installed: usize,
    pub recorded: usize,
    pub nothing: usize,
    pub failed: usize,
}

/// What a run is doing, for a progress display. A table is known by its
/// emulator id and Popper GameName.
pub enum Event<'a> {
    /// The recordings to run (cached clips go in before them), and how
    /// many of them are of ROMs (the rest look through tables' files).
    Planned { total: usize, roms: usize },
    /// A recording started: of a ROM, or a look through tables' own files.
    Started {
        rom: &'a str,
        games: Vec<(i64, &'a str)>,
        rom_recording: bool,
    },
    /// It finished.
    Finished {
        done: usize,
        total: usize,
        rom: &'a str,
        games: Vec<(i64, &'a str)>,
        outcome: Outcome,
        secs: f64,
        /// It was a ROM recording (not a look through tables' files).
        rom_recording: bool,
    },
    /// A table that won't get audio this run without a recording finishing:
    /// left as it is, or its audio couldn't be installed (`failed`).
    Skipped { game: (i64, &'a str), failed: bool },
    /// A table got audio, from `what` (see [`state::Installed::what`]).
    Installed {
        game: (i64, &'a str),
        what: &'a str,
        chosen: bool,
    },
}

/// What a ROM recording is called in [`Event::Installed`] and the manifest.
pub const ROM_RECORDING: &str = "ROM recording";

fn games(entries: &[Entry]) -> Vec<(i64, &str)> {
    entries
        .iter()
        .map(|e| (e.emu.id, e.game.name.as_str()))
        .collect()
}

pub struct Runner<'a> {
    pub cache: &'a Cache,
    pub opts: &'a Options,
    /// libpinmame: needed only for ROM recordings.
    pub dll: Option<PathBuf>,
    /// VPMU's emulator, for the tables that run on it.
    pub vpmu_dll: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub parallel: usize,
    /// Set to stop: no new recordings start, running ones are killed.
    pub cancel: Option<&'a AtomicBool>,
    pub on_progress: Option<&'a (dyn Fn(Event) + Sync)>,
    /// Where replaced Audio media goes this run (made when first needed);
    /// held while a table's audio is swapped, so the restore list is
    /// written by one thread at a time.
    pub batch: Mutex<Option<PathBuf>>,
}

/// Recordings at once: each keeps an emulator busy in real time (about one
/// core) and must keep up, or its music comes out wrong. Half the cores less
/// one, 1 to 6.
pub fn default_parallel() -> usize {
    let n = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    (n / 2).saturating_sub(1).clamp(1, 6)
}

/// Most recordings the GUI allows at once: one per logical core, since each
/// needs about a core to keep up in real time.
pub fn max_parallel() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8)
        .max(1)
}

impl Runner<'_> {
    pub fn run(&self, entries: Vec<Entry>) -> Summary {
        let summary = Mutex::new(Summary::default());
        // Cached clips go straight in.
        let mut jobs: BTreeMap<String, Job> = BTreeMap::new();
        for e in entries {
            // Nothing more starts once cancelled (chosen music is encoded
            // here).
            if self.cancelled() {
                break;
            }
            let skip = |e: &Entry| {
                self.event(Event::Skipped {
                    game: (e.emu.id, &e.game.name),
                    failed: false,
                })
            };
            match &e.status {
                Status::Cached(clip) => {
                    let clip = clip.clone();
                    let what = state::clip_what(&clip).unwrap_or_else(|| {
                        if e.from_table() {
                            "music from the table's files".into()
                        } else {
                            ROM_RECORDING.into()
                        }
                    });
                    self.install_all(&clip, std::slice::from_ref(&e), &what, &summary);
                }
                Status::Todo if e.pin.is_some() && self.pinned(&e, &summary) => {}
                // A choice that couldn't be used doesn't replace the audio
                // it gave (unless everything is being replaced).
                Status::Todo if e.pin.is_some() && e.replace && !self.opts.force => skip(&e),
                Status::Todo => {
                    // A choice that couldn't be used: what's installed
                    // instead is from the ROM or the sources found.
                    let mut e = e;
                    e.pin = None;
                    let (key, zip) = match (e.rom.clone(), e.rom_zip.clone(), &e.source_key) {
                        (Some(rom), Some(zip), _) => (rom, Some(zip)),
                        (_, None, Some(k)) => (k.clone(), None),
                        _ => {
                            skip(&e);
                            continue;
                        }
                    };
                    jobs.entry(key.clone())
                        .or_insert_with(|| Job {
                            rom: key,
                            zip,
                            entries: Vec::new(),
                        })
                        .entries
                        .push(e);
                }
                _ => skip(&e),
            }
        }
        let jobs: Vec<Job> = jobs.into_values().collect();
        self.event(Event::Planned {
            total: jobs.len(),
            roms: jobs.iter().filter(|j| j.zip.is_some()).count(),
        });
        if jobs.is_empty() {
            return summary.into_inner().unwrap_or_default();
        }
        let per = capture::run_seconds(self.opts.seconds) + 5.0;
        let eta = (jobs.len() as f64 / self.parallel as f64).ceil() * per / 60.0;
        log::info!(
            "Recording {} ROM(s), {} at a time, in real time: about {eta:.0} min",
            jobs.len(),
            self.parallel
        );

        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..self.parallel.min(jobs.len()) {
                s.spawn(|| loop {
                    if self.cancelled() {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(job) = jobs.get(i) else { break };
                    let started = Instant::now();
                    self.event(Event::Started {
                        rom: &job.rom,
                        games: games(&job.entries),
                        rom_recording: job.zip.is_some(),
                    });
                    let outcome = self.record_one(job, &summary);
                    let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                    let titles: Vec<&str> = job
                        .entries
                        .iter()
                        .map(|e| e.game.display.as_str())
                        .collect();
                    log::info!(
                        "[{n}/{}] {} ({}): {outcome:?} in {:.0} s",
                        jobs.len(),
                        job.rom,
                        titles.join(", "),
                        started.elapsed().as_secs_f64()
                    );
                    self.event(Event::Finished {
                        done: n,
                        total: jobs.len(),
                        rom: &job.rom,
                        games: games(&job.entries),
                        outcome,
                        secs: started.elapsed().as_secs_f64(),
                        rom_recording: job.zip.is_some(),
                    });
                });
            }
        });
        summary.into_inner().unwrap_or_default()
    }

    /// Encodes one of [`choices`] into the clip cache.
    fn choice_clip(&self, e: &Entry, id: &str) -> Result<(PathBuf, String)> {
        let t = e.table.as_deref().context("the table file isn't there")?;
        let tmp = work_dir().join(format!(
            "vp-audio-extract-pick-{}-{}",
            state::table_key(t),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let r = (|| {
            let found = take_choice(
                e,
                self.opts,
                self.ffmpeg.as_deref(),
                id,
                &tmp.join("sources"),
                &|| self.cancelled(),
            )?;
            wav::write(&tmp.join("clip.wav"), &found.pcm)?;
            let stem = self.cache.clip_stem(
                &format!("{}-pick", state::table_key(t)),
                self.opts.seconds,
                &self.opts.finish,
            );
            let clip = encode::encode(
                &tmp.join("clip.wav"),
                &stem,
                self.opts.format,
                self.ffmpeg.as_deref(),
            )?;
            Ok((clip, found.what))
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        r
    }

    /// A table whose music was chosen by hand gets that music. False (and
    /// it's found as usual) when the source can't be used any more.
    fn pinned(&self, e: &Entry, summary: &Mutex<Summary>) -> bool {
        let Some(id) = e.pin.as_deref() else {
            return false;
        };
        match self.choice_clip(e, id) {
            Ok((clip, what)) => {
                log::info!("{}: using the {what} (chosen for it)", e.game.display);
                summary.lock().unwrap_or_else(|e| e.into_inner()).recorded += 1;
                self.install_all(&clip, std::slice::from_ref(e), &what, summary);
                true
            }
            Err(err) => {
                log::warn!(
                    "{}: the music chosen for it: {err:#}; finding some as usual",
                    e.game.display
                );
                false
            }
        }
    }

    /// Makes one of [`choices`] the table's music: installed now, replacing
    /// its audio (kept for Restore), and used from now on.
    pub fn use_choice(&self, e: &Entry, id: &str) -> Result<String> {
        let media = e
            .emu
            .media_dir
            .as_deref()
            .context("its emulator has no media folder in Popper")?;
        let (clip, what) = self.choice_clip(e, id)?;
        let mut e = e.clone();
        e.pin = Some(id.to_string());
        e.replace = true;
        // Remembered first, so the audio is never there without the choice.
        let was = self.cache.pin(media, &e.game.name);
        self.cache
            .set_pin(media, &e.game.name, Some(id))
            .context("couldn't remember the choice")?;
        let summary = Mutex::new(Summary::default());
        self.install_all(&clip, std::slice::from_ref(&e), &what, &summary);
        if summary.into_inner().unwrap_or_default().installed == 0 {
            let _ = self.cache.set_pin(media, &e.game.name, was.as_deref());
            anyhow::bail!("couldn't install it (see the log)");
        }
        Ok(what)
    }

    fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(Ordering::SeqCst))
    }

    fn event(&self, ev: Event) {
        if let Some(f) = self.on_progress {
            f(ev);
        }
    }

    fn record_one(&self, job: &Job, summary: &Mutex<Summary>) -> Outcome {
        let tmp = work_dir().join(format!(
            "vp-audio-extract-{}-{}",
            job.rom,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let Some(zip) = &job.zip else {
            let look = self.music_from_table(job, &tmp);
            // A source that couldn't be read (no ffmpeg?) is no verdict.
            let outcome = if look.found {
                Outcome::Recorded
            } else if look.unread {
                Outcome::Failed
            } else {
                Outcome::Nothing
            };
            return self.finish(
                job,
                outcome,
                &tmp,
                &look.fingerprint,
                &look.what,
                "no music found in the table's files",
                true,
                summary,
            );
        };
        let nvram = find_nvram(&job.rom, &job.entries[0].rom_dirs);
        let first = &job.entries[0];
        let first_script = first
            .table
            .as_deref()
            .filter(|t| t.is_file())
            .and_then(|t| vpx::read_script(t).ok());
        let fp = rom_fingerprint(
            zip,
            nvram.as_deref(),
            first,
            first_script.as_deref(),
            self.opts,
        );
        // A recording much shorter than the clip is a start jingle, not the
        // music (a blank nvram leaves Attack from Mars' volume near zero
        // after it): the other ways are tried.
        let enough = full_enough(self.opts.seconds);
        // A retry that failed (killed for time, crashed) says nothing of the
        // ROM: "no music" is then not remembered as a verdict.
        let flaky = std::cell::Cell::new(false);
        let attempt = |nvram: Option<&Path>, no_escape: bool, twice: bool, bare: bool| {
            let _ = std::fs::remove_dir_all(&tmp);
            let o = match self.spawn_worker(job, &tmp, nvram, no_escape, twice, bare) {
                Ok(o) => o,
                Err(e) => {
                    log::warn!("{}: {e:#}", job.rom);
                    Outcome::Failed
                }
            };
            if o == Outcome::Failed {
                flaky.set(true);
            }
            if o != Outcome::Recorded {
                return o;
            }
            let clip = tmp.join("clip.wav");
            // Unreadable (antivirus holding it?): trust the worker.
            let Ok(pcm) = wav::read(&clip) else {
                return o;
            };
            let (len, noisy) = capture::assess(&pcm.samples, pcm.channels as u32, pcm.rate);
            if noisy {
                log::info!("{}: the recording is mostly static", job.rom);
                return Outcome::Nothing;
            }
            if len >= enough {
                return o;
            }
            log::info!(
                "{}: only {len:.1} s of sound after Start (a start jingle?)",
                job.rom
            );
            Outcome::Nothing
        };
        let builtin = job.entries.iter().any(|e| e.vpmu_builtin);
        let mut outcome = if builtin {
            // A blank SPIKE 2 machine opens Stern's Guided Setup and never
            // reaches attract mode: the cabinet's own NVRAM is the way in.
            if nvram.is_none() {
                log::info!(
                    "{}: no saved NVRAM for this VPMU set (play the table once in VPX so VPMU keeps one); trying from a blank machine",
                    job.rom
                );
            }
            // Escape is a service button there: left alone.
            let o = attempt(nvram.as_deref(), true, false, false);
            if o == Outcome::Nothing && !self.cancelled() {
                log::info!(
                    "{}: no music; trying again with Start pressed twice",
                    job.rom
                );
                attempt(nvram.as_deref(), true, true, false)
            } else {
                o
            }
        } else {
            attempt(None, false, false, false)
        };
        // From a blank nvram some machines never get past their factory
        // reset (Earthshaker) or won't start until a mechanism is
        // calibrated (Bride of Pin-bot): the cabinet's own nvram, copied,
        // gets them going.
        if outcome == Outcome::Nothing && !builtin && !self.cancelled() {
            if let Some(nv) = &nvram {
                log::info!(
                    "{}: no music; trying again from a copy of {}",
                    job.rom,
                    nv.display()
                );
                // Only a recording counts: anything else from this try
                // leaves the blank run's "no music" and goes on.
                if attempt(Some(nv), false, false, false) == Outcome::Recorded {
                    outcome = Outcome::Recorded;
                }
            }
        }
        if outcome == Outcome::Nothing && !builtin && !self.cancelled() {
            if let Some(nv) = &nvram {
                // No Fear ignores the first Start (from the cabinet's
                // nvram): once more with Start pressed twice. Kept out of
                // the first tries, so a "player 2" sound never lands in
                // the music of machines that start at once.
                log::info!(
                    "{}: no music; trying again with Start pressed twice",
                    job.rom
                );
                if attempt(Some(nv), false, true, false) == Outcome::Recorded {
                    outcome = Outcome::Recorded;
                }
            }
        }
        // Worth it only when the script gave switches to leave out.
        let has_start_switches = job
            .entries
            .iter()
            .filter_map(|e| e.table.as_deref())
            .filter(|t| t.is_file())
            .find_map(|t| vpx::read_script(t).ok())
            .is_some_and(|s| !vpx::start_switches(&s).is_empty());
        if outcome == Outcome::Nothing && has_start_switches && !self.cancelled() {
            // The switches read from the script (trough, mechanism rests,
            // the init sub's states) can also keep a game from starting
            // when one is wrong for the ROM (Theatre of Magic): once with
            // none of them, as the machine would be with its balls home
            // and the rest left to the ROM.
            log::info!(
                "{}: no music; trying again without the script's start switches",
                job.rom
            );
            if attempt(nvram.as_deref(), false, false, true) == Outcome::Recorded {
                outcome = Outcome::Recorded;
            }
        }
        if outcome == Outcome::Nothing && !builtin && !self.cancelled() {
            // The service key that skips WPC's factory-reset messages puts
            // some machines (Bally 6803: Special Force) into a test mode
            // where coins and Start do nothing: once without it.
            log::info!(
                "{}: no music; trying again without the service key",
                job.rom
            );
            if attempt(nvram.as_deref(), true, false, false) == Outcome::Recorded {
                outcome = Outcome::Recorded;
            }
        }
        // Each table's own music (its PuP pack, say: The Beatles plays all
        // its music from one, over a ROM that stays silent), kept per
        // table, since many PuP tables share one ROM.
        // A ROM PinMAME won't start (a missing parent set) says nothing
        // of the tables' own music either.
        let mut rest = job.entries.clone();
        if matches!(outcome, Outcome::Nothing | Outcome::NotStarted) && !self.cancelled() {
            // A table re-recorded because its ROM changed keeps its old
            // recording rather than swap it for its own files' music. Audio
            // that came from those files (Hook: altsound over a set without
            // sound ROMs) is no recording to keep: it's made again.
            rest.retain(|e| {
                if e.replace && !self.opts.force && !had_own_music(self.cache, e) {
                    return true;
                }
                let (got, unread) = self.own_music(e, summary);
                // Music that couldn't be read (no ffmpeg?) is no verdict.
                if unread && !got {
                    flaky.set(true);
                }
                !got
            });
            if rest.is_empty() {
                let _ = std::fs::remove_dir_all(&tmp);
                // Every table has its own music now: the ROM still gave
                // none, so a clip of it from an earlier run (a jingle)
                // mustn't come back, and the next run needn't try it again.
                if outcome == Outcome::Nothing && !flaky.get() {
                    self.cache.remove_clips(&job.rom, self.opts.seconds);
                    let why = "the ROM gave no music";
                    if let Err(e) = self
                        .cache
                        .set_verdict(&job.rom, self.opts.seconds, &fp, why)
                    {
                        log::warn!("{}: couldn't remember the result: {e:#}", job.rom);
                    }
                }
                return Outcome::Recorded;
            }
        }
        let job = &Job {
            rom: job.rom.clone(),
            zip: job.zip.clone(),
            entries: rest,
        };
        let reason = if outcome == Outcome::Nothing && builtin {
            NO_MUSIC_VPMU
        } else if outcome == Outcome::Nothing {
            "the ROM gave no music"
        } else {
            "PinMAME couldn't start the ROM"
        };
        if outcome == Outcome::Nothing && flaky.get() {
            log::info!(
                "{}: no music, but a try failed or a music file couldn't be read: not remembered, tried again next run",
                job.rom
            );
        }
        self.finish(
            job,
            outcome,
            &tmp,
            &fp,
            ROM_RECORDING,
            reason,
            !flaky.get(),
            summary,
        )
    }

    /// Looks for the music in the tables' own files; on success it's in
    /// `tmp\clip.wav`. `rom_table`: only sources trusted over a ROM.
    fn music_from_table(&self, job: &Job, tmp: &Path) -> Look {
        let mut look = Look {
            found: false,
            unread: false,
            fingerprint: String::new(),
            what: String::new(),
        };
        for e in &job.entries {
            if self.cancelled() {
                break;
            }
            let Some(t) = e.table.as_deref().filter(|t| t.is_file()) else {
                continue;
            };
            let script = vpx::read_script(t).ok();
            let dirs = vpx_dirs(&e.emu, self.opts.vpx_dir.as_deref());
            let table = source_table(e, t, script.as_deref(), &dirs, self.opts);
            if look.fingerprint.is_empty() {
                look.fingerprint = table_fingerprint(e, t, script.as_deref(), self.opts);
            }
            log::info!("{}: looking for music in the table's files", e.game.display);
            let search = sources::find(
                &table,
                self.ffmpeg.as_deref(),
                self.opts.seconds,
                &self.opts.finish,
                &tmp.join("sources"),
                &|| self.cancelled(),
            );
            look.unread |= search.unread;
            let Some(found) = search.found else {
                continue;
            };
            let _ = std::fs::remove_dir_all(tmp.join("sources"));
            if let Err(err) = wav::write(&tmp.join("clip.wav"), &found.pcm) {
                log::warn!("{}: {err:#}", e.game.display);
                continue;
            }
            log::info!("{}: using the {}", e.game.display, found.what);
            look.found = true;
            look.what = found.what;
            break;
        }
        let _ = std::fs::remove_dir_all(tmp.join("sources"));
        look
    }

    /// Music from one table's own files, cached under the table and
    /// installed for it alone. Whether it got some, and whether a source
    /// couldn't be read.
    fn own_music(&self, e: &Entry, summary: &Mutex<Summary>) -> (bool, bool) {
        let Some(t) = e.table.as_deref().filter(|t| t.is_file()) else {
            return (false, false);
        };
        let key = state::table_key(t);
        let tmp = work_dir().join(format!("vp-audio-extract-{key}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let one = Job {
            rom: key.clone(),
            zip: None,
            entries: vec![e.clone()],
        };
        let look = self.music_from_table(&one, &tmp);
        let mut ok = false;
        if look.found {
            let stem = self
                .cache
                .clip_stem(&key, self.opts.seconds, &self.opts.finish);
            match encode::encode(
                &tmp.join("clip.wav"),
                &stem,
                self.opts.format,
                self.ffmpeg.as_deref(),
            ) {
                Ok(clip) => {
                    state::set_clip_what(&clip, &look.what);
                    summary.lock().unwrap_or_else(|e| e.into_inner()).recorded += 1;
                    self.install_all(&clip, std::slice::from_ref(e), &look.what, summary);
                    ok = true;
                }
                Err(err) => log::warn!("{}: encoding failed: {err:#}", e.game.display),
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
        (ok, look.unread)
    }

    /// Encodes and installs a recording, or remembers that there was none.
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &self,
        job: &Job,
        outcome: Outcome,
        tmp: &Path,
        fp: &str,
        what: &str,
        reason: &str,
        // Whether a "no music" may be remembered as a verdict.
        verdict: bool,
        summary: &Mutex<Summary>,
    ) -> Outcome {
        let mut s = summary.lock().unwrap_or_else(|e| e.into_inner());
        match outcome {
            Outcome::Recorded => {
                drop(s);
                let wav_out = tmp.join("clip.wav");
                let stem = self
                    .cache
                    .clip_stem(&job.rom, self.opts.seconds, &self.opts.finish);
                match encode::encode(&wav_out, &stem, self.opts.format, self.ffmpeg.as_deref()) {
                    Ok(clip) => {
                        self.cache.clear_verdict(&job.rom);
                        state::set_clip_what(&clip, what);
                        summary.lock().unwrap_or_else(|e| e.into_inner()).recorded += 1;
                        self.install_all(&clip, &job.entries, what, summary);
                    }
                    Err(e) => {
                        log::warn!("{}: encoding failed: {e:#}", job.rom);
                        summary.lock().unwrap_or_else(|e| e.into_inner()).failed += 1;
                    }
                }
            }
            Outcome::Nothing | Outcome::NotStarted if self.cancelled() => {
                // Cut short: not a verdict on the ROM.
                s.failed += 1;
                drop(s);
                let _ = std::fs::remove_dir_all(tmp);
                return Outcome::Failed;
            }
            Outcome::Nothing | Outcome::NotStarted if !verdict => {
                s.nothing += 1;
            }
            Outcome::Nothing | Outcome::NotStarted => {
                s.nothing += 1;
                // A clip from an earlier run is no longer this ROM's music
                // (not for a ROM that didn't start: that says nothing of it).
                if outcome == Outcome::Nothing {
                    self.cache.remove_clips(&job.rom, self.opts.seconds);
                }
                if let Err(e) = self
                    .cache
                    .set_verdict(&job.rom, self.opts.seconds, fp, reason)
                {
                    log::warn!("{}: couldn't remember the result: {e:#}", job.rom);
                }
            }
            Outcome::Failed => s.failed += 1,
        }
        let _ = std::fs::remove_dir_all(tmp);
        outcome
    }

    /// The text of the core script the table loads (`LoadVPM ..., "6803.VBS"`),
    /// from VPX's Scripts folder or beside the table.
    fn core_script(&self, job: &Job, script: &str) -> Option<String> {
        let name = vpx::core_script_name(script)?;
        let mut dirs = Vec::new();
        for t in job.entries.iter().filter_map(|e| e.table.as_deref()) {
            if let Some(d) = t.parent() {
                dirs.push(d.to_path_buf());
                if let Some(vpx) = d.parent() {
                    dirs.push(vpx.join("Scripts"));
                }
            }
        }
        for e in &job.entries {
            for v in vpx_dirs(&e.emu, self.opts.vpx_dir.as_deref()) {
                dirs.push(v.join("Scripts"));
            }
        }
        dedupe(dirs).iter().find_map(|d| {
            std::fs::read_dir(d).ok()?.flatten().find_map(|e| {
                let f = e.file_name();
                f.to_string_lossy()
                    .eq_ignore_ascii_case(&name)
                    .then(|| std::fs::read(e.path()).ok())
                    .flatten()
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_worker(
        &self,
        job: &Job,
        tmp: &Path,
        nvram: Option<&Path>,
        no_escape: bool,
        twice: bool,
        bare: bool,
    ) -> Result<Outcome> {
        std::fs::create_dir_all(tmp)?;
        let script = job
            .entries
            .iter()
            .filter_map(|e| e.table.as_deref())
            .filter(|t| t.is_file())
            .find_map(|t| vpx::read_script(t).ok());
        let mut trough = script
            .as_deref()
            .filter(|_| !bare)
            .map(vpx::start_switches)
            .unwrap_or_default();
        if !bare && job.entries.iter().any(|e| e.vpmu_builtin) {
            for &sw in fallback_balls(&job.rom, script.as_deref()) {
                if !trough.contains(&sw) {
                    trough.push(sw);
                }
            }
        }
        let dips = script.as_deref().map(vpx::dip_switches).unwrap_or_default();
        // A ROM shared by a patched and an unpatched table is VPMU's.
        let vpmu = job.entries.iter().any(|e| e.vpmu);
        // SPIKE 2's and Pulp Fiction's system scripts are inside VPMU's
        // plugin (any on disk is a stub): their switches are known here.
        let builtin = job.entries.iter().any(|e| e.vpmu_builtin);
        let cabinet = if builtin {
            vpmu::cabinet(&job.rom).unwrap_or_default()
        } else {
            script
                .as_deref()
                .and_then(|s| self.core_script(job, s))
                .map(|core| vpx::cabinet_switches(&core))
                .unwrap_or_default()
        };
        let dll = if vpmu {
            self.vpmu_dll.as_deref().context(
                "this table runs on VPMU, and VPMU's vpmu64.dll wasn't found (install VPMU into VPX)",
            )?
        } else {
            self.dll.as_deref().context("libpinmame not found")?
        };
        let exe = std::env::current_exe().context("finding this exe")?;
        let mut cmd = Command::new(exe);
        cmd.arg("worker")
            .arg("--rom")
            .arg(&job.rom)
            .arg("--scratch")
            .arg(tmp.join("pinmame"))
            .arg("--out")
            .arg(tmp.join("clip.wav"))
            .arg("--seconds")
            .arg(self.opts.seconds.to_string())
            .arg("--fade-in")
            .arg(self.opts.finish.fade_in.to_string())
            .arg("--fade-out")
            .arg(self.opts.finish.fade_out.to_string())
            .arg("--lufs")
            .arg(
                self.opts
                    .finish
                    .lufs
                    .map_or("off".to_string(), |l| l.to_string()),
            )
            .arg("--dll")
            .arg(dll);
        if no_escape {
            cmd.arg("--no-escape");
        }
        if twice {
            cmd.arg("--start-presses").arg("2");
        }
        if let Some(nv) = nvram {
            cmd.arg("--nvram").arg(nv);
        }
        for d in &job.entries[0].rom_dirs {
            cmd.arg("--rom-dir").arg(d);
        }
        for (bank, value) in &dips {
            cmd.arg("--dip").arg(format!("{bank}={value}"));
        }
        if let Some(sw) = cabinet.coin {
            cmd.arg("--coin-switch").arg(sw.to_string());
        }
        if let Some(s) = script.as_deref() {
            for m in vpx::mechs(s) {
                cmd.arg("--mech").arg(m.to_arg());
            }
            if let Some(n) = vpx::handle_mechanics(s).filter(|&n| n > 0) {
                cmd.arg("--script-mechanics").arg(n.to_string());
            }
        }
        if let Some(sw) = cabinet.start {
            cmd.arg("--start-switch").arg(sw.to_string());
        }
        if !trough.is_empty() {
            cmd.arg("--trough").arg(
                trough
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
            cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }
        if trough.is_empty() {
            log::info!(
                "{}: no trough or mechanism switches found in the table script; the game may not start",
                job.rom
            );
        } else {
            log::debug!("{}: start switches {trough:?}", job.rom);
        }
        if cabinet.coin.is_some() || cabinet.start.is_some() {
            log::debug!(
                "{}: coin switch {:?}, Start switch {:?} (from the core script)",
                job.rom,
                cabinet.coin,
                cabinet.start
            );
        } else if script.as_deref().and_then(vpx::core_script_name).is_some() {
            log::debug!(
                "{}: core script not found or names no coin/Start switch",
                job.rom
            );
        }
        let mut child = cmd.spawn().context("starting the recording process")?;
        kill_with_us(&child);
        let rom = job.rom.clone();
        let pipes: Vec<Box<dyn std::io::Read + Send>> = vec![
            Box::new(child.stdout.take().context("no stdout")?),
            Box::new(child.stderr.take().context("no stderr")?),
        ];
        let readers: Vec<_> = pipes
            .into_iter()
            .map(|p| {
                let rom = rom.clone();
                std::thread::spawn(move || {
                    // Raw bytes to EOF: PinMAME's own output needn't be
                    // UTF-8, and a reader that stops would let the pipe fill
                    // and stall the worker.
                    let mut r = std::io::BufReader::new(p);
                    let mut buf = Vec::new();
                    while matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
                        let line = String::from_utf8_lossy(&buf);
                        log::info!("  {rom} | {}", line.trim_end());
                        buf.clear();
                    }
                })
            })
            .collect();
        let timeline = capture::Timeline::NORMAL;
        // The worker gives up itself at 1.5x + 15 s after PinMAME runs; this
        // leaves room for loading, ROM copies and the levelling passes.
        let limit = Duration::from_secs_f64(timeline.max_seconds(self.opts.seconds) * 1.5 + 150.0);
        let started = Instant::now();
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break Some(st);
            }
            if self.cancelled() {
                log::info!("{}: cancelled", job.rom);
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            if started.elapsed() > limit {
                log::warn!(
                    "{}: still running after {} s; stopped",
                    job.rom,
                    limit.as_secs()
                );
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        for r in readers {
            let _ = r.join();
        }
        let wav_ok = tmp.join("clip.wav").is_file();
        Ok(match status.and_then(|s| s.code()) {
            Some(EXIT_RECORDED) if wav_ok => Outcome::Recorded,
            Some(EXIT_NOTHING) => Outcome::Nothing,
            Some(EXIT_NOT_STARTED) => Outcome::NotStarted,
            _ => Outcome::Failed,
        })
    }

    fn install_all(&self, clip: &Path, entries: &[Entry], what: &str, summary: &Mutex<Summary>) {
        for e in entries {
            let Some(media) = e.emu.media_dir.as_deref() else {
                continue;
            };
            let replace = self.opts.force || e.replace;
            let installed = if replace {
                // The old audio is kept, so a re-record can be undone
                // (Restore), and put back if the new one can't be written.
                let mut batch = self.batch.lock().unwrap_or_else(|e| e.into_inner());
                let dir = batch
                    .get_or_insert_with(|| backup::new_batch(&self.cache.dir))
                    .clone();
                // Only `Game.<ext>`: numbered tracks added by hand stay.
                match backup::set_aside_plain(media, &e.game.name, &dir) {
                    Err(err) => Err(err.context("couldn't set the old audio aside")),
                    Ok(moved) => {
                        let r = popper::install(clip, media, &e.game.name, true);
                        if r.is_err() {
                            backup::put_back(&moved);
                        }
                        r
                    }
                }
            } else {
                popper::install(clip, media, &e.game.name, false)
            };
            match installed {
                Ok(dest) => {
                    log::info!("{}: wrote {}", e.game.display, dest.display());
                    // VPX 10.9's own frontend reads the table's medias folder.
                    if let Some(t) = e.table.as_deref().filter(|t| t.is_file()) {
                        match popper::install_table_media(clip, t) {
                            Ok(Some(m)) => log::info!("{}: wrote {}", e.game.display, m.display()),
                            Ok(None) => log::debug!(
                                "{}: its medias folder already has (Audio) media",
                                e.game.display
                            ),
                            Err(err) => log::warn!("{}: {err:#}", e.game.display),
                        }
                    }
                    let source = source_id(e, self.opts);
                    self.cache
                        .set_installed(media, &e.game.name, &source, what, &dest);
                    summary.lock().unwrap_or_else(|e| e.into_inner()).installed += 1;
                    self.event(Event::Installed {
                        game: (e.emu.id, &e.game.name),
                        what,
                        chosen: e.pin.is_some(),
                    });
                }
                Err(err) => {
                    log::warn!("{}: {err:#}", e.game.display);
                    self.event(Event::Skipped {
                        game: (e.emu.id, &e.game.name),
                        failed: true,
                    });
                }
            }
        }
    }
}

/// The shortest recording that counts as the table's music for a clip of
/// `seconds`: anything shorter is taken for a start jingle.
pub(crate) fn full_enough(seconds: u32) -> f64 {
    (seconds as f64 * 0.5).min(10.0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn jingle_threshold() {
        assert_eq!(super::full_enough(30), 10.0);
        assert_eq!(super::full_enough(10), 5.0);
    }

    #[test]
    fn nvram_beside_the_roms_folder() {
        let dir = tempfile::tempdir().unwrap();
        let roms = dir.path().join("VPinMAME").join("roms");
        let nv = dir.path().join("VPinMAME").join("nvram");
        std::fs::create_dir_all(&roms).unwrap();
        std::fs::create_dir_all(&nv).unwrap();
        assert_eq!(find_nvram("esha_la3", std::slice::from_ref(&roms)), None);
        std::fs::write(nv.join("esha_la3.nv"), [0u8; 16]).unwrap();
        assert_eq!(
            find_nvram("esha_la3", &[dir.path().join("x"), roms]),
            Some(nv.join("esha_la3.nv"))
        );
    }

    use super::*;

    #[test]
    fn cut_clip_short_of_the_length_asked_for() {
        // 2 channels at 1000 Hz: 2000 samples a second.
        assert!(cut_short(8 * 2000, 2, 1000, 60));
        assert!(!cut_short(60 * 2000, 2, 1000, 60));
        assert!(!cut_short(59 * 2000 + 1000, 2, 1000, 60));
    }
    use rusqlite::Connection;

    fn opts(roms: &Path) -> Options {
        Options {
            seconds: 30,
            finish: capture::Finish::default(),
            format: Format::Mp3,
            force: false,
            retry: false,
            reclip: false,
            include_hidden: false,
            games: Vec::new(),
            extra_rom_dirs: vec![roms.to_path_buf()],
            vpx_dir: None,
            popper_dir: None,
            changed: false,
        }
    }

    #[test]
    fn known_balls_only_where_the_script_shows_none() {
        // Dungeons & Dragons: numbers of the table's own, translated later.
        let dnd = "With bsTrough\n.InitSwitches Array(1071, 1070, 1069)\nEnd With\n";
        assert_eq!(fallback_balls("dnd_111h", Some(dnd)).len(), 9);
        assert_eq!(fallback_balls("dnd_111h", None).len(), 9);
        let plain = "With bsTrough\n.InitSwitches Array(20, 19, 18, 17, 16)\nEnd With\n";
        assert!(fallback_balls("dnd_111h", Some(plain)).is_empty());
        assert!(fallback_balls("godzilla_116h", None).is_empty());
    }

    #[test]
    fn plan_sorts_tables_into_what_happens_to_them() {
        let dir = tempfile::tempdir().unwrap();
        let (media, tables, roms) = (
            dir.path().join("media"),
            dir.path().join("tables"),
            dir.path().join("roms"),
        );
        for d in [&media, &tables, &roms] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(media.join("Audio")).unwrap();
        std::fs::write(media.join("Audio").join("Has Audio.mp3"), b"x").unwrap();
        std::fs::write(roms.join("afm_113b.zip"), b"zip").unwrap();
        std::fs::write(roms.join("no_such_rom.zip"), b"zip").unwrap();
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&format!(
            "CREATE TABLE Emulators (EMUID INTEGER, EmuName TEXT, DirMedia TEXT, DirGames TEXT, DirRoms TEXT, EmuLaunchDir TEXT, GamesExt TEXT);
             INSERT INTO Emulators VALUES (1, 'Visual Pinball X', '{m}', '{t}', NULL, NULL, 'vpx');
             CREATE TABLE Games (GameID INTEGER, EMUID INTEGER, GameName TEXT, GameDisplay TEXT, GameFileName TEXT, ROM TEXT, Visible INTEGER);
             INSERT INTO Games VALUES (1, 1, 'Has Audio', NULL, 'a.vpx', 'afm_113b', 1);
             INSERT INTO Games VALUES (2, 1, 'AFM', NULL, 'b.vpx', 'AFM_113b', 1);
             INSERT INTO Games VALUES (3, 1, 'AFM Mod', NULL, 'c', 'afm_113b', 1);
             INSERT INTO Games VALUES (4, 1, 'Original', NULL, 'd.vpx', NULL, 1);
             INSERT INTO Games VALUES (5, 1, 'No Zip', NULL, 'e.vpx', 'nope', 1);
             INSERT INTO Games VALUES (6, 1, 'Twilight', NULL, 'f.vpx', 'no_such_rom', 1);",
            m = media.display(),
            t = tables.display()
        ))
        .unwrap();
        let db = Db::from_conn(c);
        let cache = Cache::open(Some(&dir.path().join("cache"))).unwrap();
        cache
            .set_verdict(
                "no_such_rom",
                30,
                &state::fingerprint(&roms.join("no_such_rom.zip"), None),
                "the ROM gave no music",
            )
            .unwrap();
        let plan = plan(&db, &cache, &opts(&roms)).unwrap();
        let by = |n: &str| plan.iter().find(|e| e.game.name == n).unwrap();
        assert!(matches!(by("Has Audio").status, Status::HasAudio(_)));
        assert!(matches!(by("AFM").status, Status::Todo));
        assert_eq!(
            by("AFM Mod").table.as_deref(),
            Some(tables.join("c.vpx").as_path())
        );
        assert!(matches!(by("AFM Mod").status, Status::Todo));
        assert!(matches!(by("Original").status, Status::NoRom));
        assert!(matches!(by("No Zip").status, Status::RomZipMissing(_)));
        assert!(matches!(by("Twilight").status, Status::Verdict(_)));

        // A clip recorded earlier for the ROM is reused.
        std::fs::write(
            cache
                .clip_stem("afm_113b", 30, &capture::Finish::default())
                .with_extension("mp3"),
            [7u8; 2048],
        )
        .unwrap();
        let plan2 = super::plan(&db, &cache, &opts(&roms)).unwrap();
        assert!(matches!(
            plan2.iter().find(|e| e.game.name == "AFM").unwrap().status,
            Status::Cached(_)
        ));

        // Installing it gives both tables on that ROM their audio.
        let runner = Runner {
            cache: &cache,
            opts: &opts(&roms),
            dll: None,
            vpmu_dll: None,
            ffmpeg: None,
            parallel: 1,
            cancel: None,
            on_progress: None,
            batch: Default::default(),
        };
        let s = runner.run(plan2);
        assert_eq!(s.installed, 2);
        assert!(media.join("Audio").join("AFM.mp3").is_file());
        assert!(media.join("Audio").join("AFM Mod.mp3").is_file());

        // With --changed, audio stays while its ROM zip is the same...
        let changed = Options {
            changed: true,
            ..opts(&roms)
        };
        let status = |plan: &[Entry], n: &str| {
            let e = plan.iter().find(|e| e.game.name == n).unwrap();
            (e.status.clone(), e.replace)
        };
        let p = super::plan(&db, &cache, &changed).unwrap();
        assert!(matches!(status(&p, "AFM"), (Status::HasAudio(_), false)));
        assert!(matches!(
            status(&p, "Has Audio"),
            (Status::HasAudio(_), false)
        ));
        assert!(matches!(
            status(&p, "Twilight"),
            (Status::Verdict(_), false)
        ));

        // ...and is re-recorded once the zip changes,
        std::fs::write(roms.join("afm_113b.zip"), b"a newer zip").unwrap();
        let p = super::plan(&db, &cache, &changed).unwrap();
        assert!(matches!(status(&p, "AFM"), (Status::Todo, true)));
        assert!(p
            .iter()
            .find(|e| e.game.name == "AFM")
            .unwrap()
            .existing
            .is_some());
        // (from its own files again only if that's where it came from)
        let afm = p.iter().find(|e| e.game.name == "AFM").unwrap();
        let audio = media.join("Audio").join("AFM.mp3");
        let was = cache.installed(&media, "AFM").unwrap();
        cache.set_installed(&media, "AFM", &was.source, ROM_RECORDING, &audio);
        assert!(!had_own_music(&cache, afm));
        cache.set_installed(&media, "AFM", &was.source, "altsound music a.ogg", &audio);
        assert!(had_own_music(&cache, afm));
        // (not audio this tool didn't make)
        assert!(matches!(
            status(&p, "Has Audio"),
            (Status::HasAudio(_), false)
        ));
        // but not without --changed,
        let p = super::plan(&db, &cache, &opts(&roms)).unwrap();
        assert!(matches!(status(&p, "AFM"), (Status::HasAudio(_), false)));
        // nor when the audio was replaced by hand since.
        std::fs::write(media.join("Audio").join("AFM.mp3"), b"my own").unwrap();
        let p = super::plan(&db, &cache, &changed).unwrap();
        assert!(matches!(status(&p, "AFM"), (Status::HasAudio(_), false)));
    }

    #[test]
    fn game_filter_matches_name_display_or_rom() {
        let dir = tempfile::tempdir().unwrap();
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE Emulators (EMUID INTEGER, EmuName TEXT, DirMedia TEXT, DirGames TEXT, DirRoms TEXT, EmuLaunchDir TEXT);
             INSERT INTO Emulators VALUES (1, 'Visual Pinball X', NULL, NULL, NULL, NULL);
             CREATE TABLE Games (GameID INTEGER, EMUID INTEGER, GameName TEXT, GameDisplay TEXT, GameFileName TEXT, ROM TEXT, Visible INTEGER);
             INSERT INTO Games VALUES (1, 1, 'Medieval Madness (Williams 1997)', 'Medieval Madness', 'mm.vpx', 'mm_109c', 1);
             INSERT INTO Games VALUES (2, 1, 'Other', NULL, 'o.vpx', 'other', 1);
             INSERT INTO Games VALUES (3, 1, 'Diner (Williams 1990)', 'Diner (Williams 1990)', 'd.vpx', NULL, 1);",
        )
        .unwrap();
        let db = Db::from_conn(c);
        let cache = Cache::open(Some(dir.path())).unwrap();
        for w in [
            "medieval madness",
            "MM_109C",
            "Medieval Madness (Williams 1997)",
            "Medieval Madness ",
        ] {
            let mut o = opts(dir.path());
            o.games = vec![w.into()];
            let p = plan(&db, &cache, &o).unwrap();
            assert_eq!(p.len(), 1, "{w}");
            assert!(matches!(p[0].status, Status::NoMediaDir));
        }
        let mut o = opts(dir.path());
        o.games = vec!["madness".into()];
        assert_eq!(plan(&db, &cache, &o).unwrap().len(), 1, "part of the name");
        let mut o = opts(dir.path());
        o.games = vec!["diner".into()];
        let p = plan(&db, &cache, &o).unwrap();
        assert_eq!(p.len(), 1, "display name without its (Maker Year)");
        assert_eq!(p[0].game.name, "Diner (Williams 1990)");
    }
}

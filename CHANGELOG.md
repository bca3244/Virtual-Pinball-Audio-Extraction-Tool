# Changelog

Releases are published automatically when the version in `Cargo.toml` changes.

## 0.4.4

- **Altsound tables with a changed ROM**: a table whose audio came from its own files (altsound, a PuP pack) because its ROM is silent gets it from there again when its ROM zip changed. Hook (Data East 1992), whose set had no sound ROMs, reported no music instead.
- **A new date isn't a new ROM**: a ROM zip now counts as changed only when the files in it changed, not when it was copied or packed again. Audio made by an older version is compared by size and date one last time.

## 0.4.3

- **VPMU tables whose `cGameName` isn't the ROM**: the set is now read from what the script hands to VPMU's own controller, also through a constant. Godzilla (Stern 2021) Pro names only its backglass in `cGameName`, so the tool looked for a ROM that doesn't exist and reported no music.
- **Hint for new SPIKE 2 machines**: when such a machine gives no music, the message now says that its first-run setup screens may still need to be finished in VPX. It is tried again once its saved NVRAM changes.

## 0.4.2

- **Music from inside a VPMU game set**: when a VPMU table's recording is silent (Evil Dead: Spooky Pinball's games play their sound in a program of their own), the music is taken from the music files in the game set's zip. Normal-play music comes first; stingers and endings are passed over. *Music…* lists all of them to choose from. A set marked as having no music before is tried again if it has such files.
- **Unreadable music isn't a verdict**: when a silent ROM's table has music that can't be read (ffmpeg missing), the ROM is no longer remembered as having no music.
- A silent VPMU table no longer falls back to a long sound that isn't named as music.

## 0.4.1

- **Dungeons & Dragons and Jurassic Park (Stern) on VPMU**: these tables' scripts don't show which switches hold the balls (one translates its switch numbers, the other sets them in a loop), so the game never started and the ROM was marked as having no music. The tool now knows both machines' ball switches by title, and tries a ROM again that was marked that way before.
- **Tables for VPMU and another emulator**: a script that also names the other emulator's system script (Dungeons & Dragons) is now recognised as a SPIKE 2 machine by its ROM set, so its coin and Start switches are pressed.

## 0.4.0

- **VPMU tables**: tables that run on [VPMU](https://github.com/VPMUnleashed/vpmu) (VPX 10.9: Stern SPIKE 2, Chicago Gaming's and Pedretti Gaming's remakes) are recorded with VPMU's own `vpmu64.dll`, found in VPX's `plugins\vpmu` folder. SPIKE 2 machines start from the table's saved NVRAM (a blank one opens Stern's Guided Setup), get coins and Start by title, and their 2-11 GB ROM sets are read where they are, never copied.
- **Sidecar scripts**: a `<table>.vbs` beside the table (vpmu-patcher's, or a script fix) is read in place of the script inside the `.vpx`, as VPX runs it.
- **Standalone frontend audio**: each table that gets Popper audio also gets it in its own folder, as `medias\(Audio) <table>.mp3` (the layout VPX 10.9's frontend and other standalone frontends read), when it has none there yet.
- **ROM name fix**: `cGameName` is matched as a whole name, so a `B2ScGameName` line before it is no longer taken for the ROM.

## 0.3.8

- **New-version notice**: at startup the window and the command line ask GitHub whether a newer full release is out (pre-releases never count) and, if so, say so with a link to its release page. Notify only: nothing is downloaded or installed. GitHub is asked at most once a day (the answer is kept in `data\update-check.txt`), a dismissed notice stays hidden for that version, it never delays startup, and it stays silent when offline. Turn it off with the new Settings checkbox, `--no-update-check`, or `VPAE_NO_UPDATE_CHECK=1`.

## 0.3.7

- **libpinmame fallback**: when Visual Pinball's own libpinmame (`plugins\pinmame\pinmame64.dll`, VPX 10.8.1+) can't be found and a ROM needs recording, the official PinMAME team build (3.7.0-477, Windows x64) is downloaded from PinMAME's GitHub release, checked against its pinned SHA-256, and unpacked unchanged into `data\pinmame\`. It is downloaded rather than shipped because PinMAME's license allows passing it on only in its original archive. `vp-audio-extract fetch-pinmame` downloads it ahead of time; `record --no-download` turns the download off.

## 0.3.6

Dependency updates (from Dependabot); no intended change in behaviour.
- egui/eframe 0.37 → 0.38 (the window), windows 0.62 → 0.101 (Windows APIs), cfb 0.16 → 0.17 (reading .vpx tables), anyhow and clap patch releases, and the rest of the lock file refreshed (drops four yanked crates: serde 1.0.229 and friends, pin-project-lite 0.2.18).

## 0.3.5

No change to the app itself; how it is built and published.
- **Checksums and provenance**: each release has a `SHA256SUMS.txt` for its zip and exes, and a signed build-provenance attestation, so a download can be checked against what GitHub built from this repository (`gh attestation verify <file> --repo bca3244/Virtual-Pinball-Audio-Extraction-Tool`).
- **Pinned build steps**: the GitHub Actions used to build are pinned to exact commits (Dependabot proposes updates), the release job has only the permissions it needs, and released exes are built without a reused build cache.

## 0.3.4

Fixes from a security and bug audit.
- **A recording that falls behind isn't a verdict**: when the PC is too busy for PinMAME to keep up and a recording ends before the clip is whole, it now counts as failed and is tried again next run. Before, a short piece was taken for a start jingle and the ROM remembered as "no music", or a cut-short clip was installed.
- **ffmpeg reads only local audio and video files**: a table, PuP pack or music file that is really a playlist (HLS and the like) is refused, so a crafted file can't make ffmpeg open other paths such as a network share. An ffmpeg too old for these options is still used, as before (the log says so).
- **Releases**: published files are never replaced by a re-pushed tag, and releases come only from main.

## 0.3.3

Fixes from a full code review (Fable). Nothing here changes what music a table gets in normal use; it closes gaps where a crash, a timeout or an odd file could leave the wrong result behind.
- **Clips are written whole or not at all**: encodes go to a `.part` file and are renamed once complete, so an encode killed midway can't leave a broken clip that a later run installs as "cached". ffmpeg encodes time out after 2 minutes, and ffmpeg runs end with the app.
- **A retry that failed isn't a verdict**: if a ROM gave no music but one of its retries crashed or timed out, "no music" is no longer remembered; the next run tries it again.
- **Backups never overwrite**: files set aside for Restore are moved without replacing anything (and keep their dates across drives), so two removals at the same moment can't overwrite each other's backups.
- **Restore never lands beside other audio**: an old `Game.ogg` isn't put back next to a new `Game.mp3` (Popper would get two). Remove the new one first; the banner now says so, and files that couldn't be moved back (in use) are reported as such. The restore list is updated without dropping lines added meanwhile.
- **Install checks**: a GameName that can't be a file name (`:`, `\`, `..`) is refused, a `Game.<other ext>` added during a run isn't doubled, and a failed install leaves no `.vpae-part` file.
- **Table files**: `PlayMusic MusicDir & "\" & song` no longer pulls in every file in the shared Music folder; PuP *Soundtrack* folders are read (they were skipped as sound effects); altsound CSVs honour quoted names; script paths can't climb out with `..` or a drive letter; altsound entries must be audio files; `Private`/`Public Const` and `&H` constants are read; `PlaySound ..., -10` isn't taken for a loop.
- **Script values to PinMAME are bounded**: switch numbers -64 to 255, mechanism values clamped, at most 10 mechanisms.
- **Music… window**: *Use* on the ROM row keeps the chosen music if the re-record installs nothing (failed, cancelled, no music), instead of silently forgetting it. The ROM row shows *In use* for tables whose automatic music is a PuP pack or table music (silent ROMs), and offers *Use* for audio restored or put there by hand. *Music…* stays available while a hand-picked file is in place.
- **The window never hangs on an internal error**: a crash in a background task (reading tables, counting music, previews, Use) now ends with a message instead of a spinner forever, and every crash is written to the log. Closing the window while Music… is installing waits for it.
- Smaller: the levelled clip's true peak is always under the limit; the app waits longer for a slow worker before killing a good recording; CLI `--parallel` is capped at the core count; ROM copies in the scratch folder aren't read-only; settings are saved atomically (failures logged); the log starts afresh past 10 MB; relative PATH entries aren't searched for ffmpeg.

## 0.3.2

An obvious way back to the ROM recording: the Music… window lists **ROM recording (automatic)** first (*Automatic* for tables without a ROM), and its *Use* installs it at once, keeping the chosen music for Restore…. Tables sent back with 0.3.1's *Automatic* offer it too. Tested on the cabinet with beta.2; no changes since.

## 0.3.2-beta.2

- Tables sent back with 0.3.1's *Automatic* (which kept the chosen file) offer *Use* on the ROM recording row too, instead of showing *In use*.
- If Popper can't be read when that recording should start, a banner says so.

## 0.3.2-beta.1

- The Music… window lists **ROM recording (automatic)** as its first row (*Automatic* for tables without a ROM). Its *Use* goes back to it at once: the table is recorded again (or a clip already recorded is installed), its old audio kept for Restore…, and the choice forgotten. Before, *Automatic* only forgot the choice and left the chosen music in place. It also shows *In use* only when the audio really is the automatic one.

## 0.3.1

- *Music…* is offered only for tables whose files hold music to choose from (or whose music was already chosen by hand, to go back to Automatic). The list looks through the table files in the background after it loads (about 45 s for 137 tables), and the log says how many have a choice; hovering a greyed-out button says why. The look pauses while recording.

## 0.3.1-beta.1

- *Music…* is offered only for tables whose files hold music to choose from (or whose music was already chosen by hand, to go back to Automatic). The list looks through the table files in the background after it loads; hovering a greyed-out button says why.

## 0.3.0

A reworked window. Chips under the list show one kind of table at a time, and the column headers sort. The options moved into *Settings…*, which also shows the libpinmame and ffmpeg found. During a run each table shows what it's doing, and the progress bar says how long is left. A *Source* column says where each table's audio came from, and a banner sums up each run. Closing mid-run asks first. Keyboard shortcuts: Ctrl+F, Esc, Ctrl+A, Shift-click and Space. Changes since beta.3, from cabinet testing and the final review:
- ffmpeg can be chosen in *Settings…*, which says when none is found. Without it, music from PuP packs, altsound and table files can't be read, and the banner after a run now says so. A chosen ffmpeg that has gone missing falls back to Popper's.
- A PuP pack folder named in two cases (`Matrix`, `matrix`) is looked through once.

## 0.3.0-beta.3

Fixes from review:
- *Record* installs a clip recorded earlier with the same settings at once, as the list says, instead of recording it again (`--retry` on the command line still records again).
- The time left counts only ROM recordings, and guesses before the first one finishes; looks through table files no longer make it far too low.
- The window can always be closed: a second close after *Stop and close* closes at once, and a run that breaks down ends instead of holding the window open.
- Tables left out of a run (or whose audio couldn't be written) no longer stay on "waiting to record…"; after Cancel, chosen music isn't encoded any more.
- ROMs that really gave no music count as that in the banner after a Cancel, not as failures.
- Source shows PuP or altsound only for music from those, not for any path containing the word.
- Space presses a focused button or checkbox rather than playing.

## 0.3.0-beta.2

GUI:
- Each table in a run shows what it's doing: waiting, recording (with the time so far), got audio (and from what), no music or failed. The progress bar counts recordings and tables and says about how long is left.
- A *Source* column says where audio this tool made came from (ROM, PuP, altsound, table, chosen), with the file on hover. Audio from before this version shows its kind once it's made again.
- The banner after a run sums it up: "12 tables got audio (9 ROM, 2 PuP, 1 altsound); 2 gave no music: …".
- Closing the window while recording asks first, then stops the recordings and closes once they have stopped.
- Play buttons stay usable during a run, except on the tables in it.

The manifest in `data\installed\` notes what each table's audio is (`what=`); older files still read.

## 0.3.0-beta.1

GUI:
- Chips under the list show one kind of table at a time (*Has audio*, *Missing*, *Changed*, *No music last time*, *Can't record*), with counts and "showing X of Y".
- Click a column header to sort by title, ROM or status.
- The options moved into *Settings…*; the toolbar keeps the Popper folder, Rescan, Restore… and a short summary of the settings. *Replace existing audio* sits next to Record.
- The toolbar warns when libpinmame can't be found (or the chosen file is VPinMAME's), and Settings shows the DLL it found.
- When Popper can't be read, the list says why and offers *Choose Popper folder…*.
- Keyboard: Ctrl+F filter, Esc clears it, Ctrl+A ticks the rows shown, Shift-click ticks a range, Space plays or stops the last row clicked. Confirm dialogs focus Cancel.

## 0.2.0

Every clip at an even loudness (EBU R128, -16 LUFS, true peak under -1 dBTP), with fades and lengths up to 120 s. Tables whose ROM or table changed since their audio was made can be recorded again (`--changed`, or in the GUI). Each table's music can be chosen by hand in the GUI (*Music…*). The GUI shows results in a banner and only acts on the rows shown. Changes since beta.4, from the final review:
- Replacing audio sets aside only `Game.<ext>`; numbered tracks you added (`Game01.mp3`) stay in Popper.
- *Automatic* in the music window doesn't claim a file you put there by hand.
- Moving the tables, PuP or altsound folders no longer makes table-sourced audio count as changed.
- A chosen music file that can't be used at record time keeps the audio it gave, rather than re-recording it every run.
- Restore puts a file back where it was, even when its name was reused in the batch.

## 0.2.0-beta.4

- **Choose a table's music by hand:** the GUI's *Music…* button lists the music found in the table's files, altsound and PuP pack. ▶ plays each one as it would be installed, and *Use* installs it (the old audio is kept for Restore) and keeps it for that table when it's recorded again. *Automatic* goes back to the ROM recording or the best source.
- Very quiet ROMs (Apollo 13, Goldeneye: Sega boards at about -60 dBFS) are now levelled too: levelling may add up to +48 dB (was +30).
- The true peak (between samples) is held under -2 dBTP before encoding, so MP3s stay under -1 dBTP. Before, a few came out at 0 dBTP.
- GUI:
  - results and errors of Record, Remove and Restore show in a banner, not only in the log;
  - rows hidden by the filter aren't acted on, and the confirm dialogs name the tables;
  - *Select missing or changed* skips ROMs that gave no music last time;
  - *Replace existing audio* isn't remembered between launches, and *At once* is;
  - a Popper folder that doesn't read isn't saved;
  - Cancel shows that it's cancelling;
  - the ROM filter ignores case;
  - hover help for fades and loudness.
- Clips cached by earlier betas are recorded again (new levelling).

## 0.2.0-beta.3

- Tables whose ROM zip or table files changed since this tool made their audio can be recorded again: `record --changed`, or in the GUI they show as "changed since its audio was made", *Select missing or changed* picks them, and Record asks before replacing. Audio you replaced by hand, or that this tool didn't make, is left alone. A ROM zip that has gone missing, or a changed ROM that now gives no music, keeps the old recording.
- Audio that gets replaced (Replace, `--force`, or a changed table) is moved to `data\removed\<time>\` first, so *Restore* (or `restore`) can put it back, and it's put back at once if the new file can't be written.
- A clip cached before its ROM zip was last changed is recorded again rather than reused.

## 0.2.0-beta.2

- Fixed: beta.1's `record` and `scan` crashed at startup (the new `--lufs` option was declared and read as different types). `--lufs -16` with a space also works now, as well as `--lufs=-16`.

## 0.2.0-beta.1

- Every clip is levelled to the same loudness (EBU R128 integrated loudness, -16 LUFS by default) with a look-ahead limiter keeping peaks under -1 dBFS, so quiet tables like Apollo 13 or Goldeneye play about as loud as the rest. `--lufs off` (or unticking "Even loudness" in the GUI) keeps the old peak normalisation.
- Fade-in and fade-out lengths can be set (`--fade-in`, `--fade-out`, or in the GUI; defaults 0 and 1 s), and clips can be up to 120 s long.
- Cached clips are kept per length, loudness and fades, so changing a setting records fresh ones. Audio already in Popper changes only when it's re-recorded (Replace).

## 0.1.0

First full release. On the cabinet it gave 136 of 137 tables their music: ROM recordings (with retries from the cabinet's nvram, Start pressed twice, without the script's start switches, and without the service key), and for tables whose ROM gives none, altsound, music the script plays, sounds stored in the table, and PuP pack music including music videos. The GUI lists every table with its ROM and lets you play, record and remove Audio media. Changes since beta.23: none.

## 0.1.0-beta.23

- The ROM column also shows the ROM for tables that already have audio: their script is read for it when Popper's ROM field is empty (most tables), as it already was for tables without audio.

## 0.1.0-beta.22

- A table whose Popper ROM field is empty and whose script names its ROM only through the controller (`Controller.GameName = "shrkysht"`, or `.GameName = "..."` in a `With Controller` block) is now recorded from that ROM. Sharkey's Shootout was taken for a table without a ROM.

## 0.1.0-beta.21

Four ways of finding music that never produced any in two full runs over 137 tables are gone, so silent ROMs are given up on sooner:
- the retry with a slower boot sequence;
- the ROM-wide fallback to its altsound or a PuP pack named after it (each table's own music, which looks in the same places, covers it);
- a `music` folder beside the table that the script doesn't name;
- keeping a start jingle when nothing longer turns up (a ROM that only gives a jingle now counts as "no music").

A ROM's "no music" verdict also changes when the music sources of its table do (an altsound folder or PuP pack added), so it's tried again then.

## 0.1.0-beta.20

Fixes from a code review of beta.15 to beta.19:
- A table's own music, kept when its ROM gave none, is now found again on later runs. When every table on a ROM has its own music, the ROM is remembered as silent, so an old jingle of it can't come back over that music.
- PuP videos count as music only in plain music folders or when played on a music screen. A video in an attract or background folder ranks below a music track stored in the table, and must be at least 20 s long.
- On a PuP music screen, callout, voice, sound-effect and SFX folders are left out, a trigger that names one file adds only that file, and the result must be long enough to be music.
- A file that can't be read counts toward the 8 tries per table, and a video with no sound no longer keeps a "no music" verdict from being remembered.
- A ROM that PinMAME won't start also gets each table's own music.
- The retry without the script's start switches is skipped when the script gives none, since it would just repeat an earlier try.

## 0.1.0-beta.19

- A ROM that stays silent after Start is tried once more without the switches read from its script (trough, mechanism rests, init states), which can keep a game from starting when one is wrong for the ROM. Theatre of Magic starts and plays its music this way.
- `--show-display` prints DMD frames at full resolution, so their text can be read.

## 0.1.0-beta.18

- The worker's `--show-display` diagnostic also prints DMD frames (as text, about once a second while they change) and which solenoids fired every 2 s, to see why a game doesn't start.

## 0.1.0-beta.17

- A PuP pack's music is also found through the playlists its `triggers.pup` plays on a music screen (`screens.pup`: Music, MusicVideos or MusicOnly), and the sound of music videos (mp4 and the like) counts. Linkin Park and Nine Inch Nails keep their songs as music videos this way.

## 0.1.0-beta.16

- Both exes have an app icon in the Rusty Popper wheel style (copper ring, chrome note), and the GUI window uses it in the title bar and Alt-Tab.
- The GUI's "At once" setting goes up to one recording per logical CPU core instead of stopping at 8. The CLI's `--parallel` was never capped.

## 0.1.0-beta.15

- PinMAME runs with "Skip Pinball Startup Test" on, as VPinMAME does by default. Theatre of Magic's ROM failed its own check ("INCORRECT U22") and never started a game without it.
- When a ROM gives no music, each table on it also gets the music in its own files (its PuP pack, a script or embedded music track), kept for that table alone since many PuP tables share one ROM. The Beatles plays its music from its PuP pack this way.

## 0.1.0-beta.14

- A script mechanism without a length is no longer handed to PinMAME, which divides by it and crashed at once (Red & Ted's Road Show).
- Sound names with "fx" run into a word (`gotfx-dragonwings`) count as effects, not music (Game of Thrones).

## 0.1.0-beta.13

- A ROM that stays quiet from the cabinet's nvram is tried once more with Start pressed twice. No Fear ignores the first press and now records its music.

## 0.1.0-beta.12

- Music stored in a table as MP3 sounds is found when the script lists it as music (Game Logic Framework's `AddMusic`), or when it's named `mus_...`. Voice lines and callouts (`voc_...`) no longer count as music. Dark Chaos now gets its music.
- Tables whose search found nothing before are looked at again.
- `--game` also matches part of a table's name ("No Fear" for "No Fear - Dangerous Sports").

## 0.1.0-beta.11

- The play and stop buttons are drawn as a triangle and a square instead of font symbols, which showed up as empty boxes on some PCs.

## 0.1.0-beta.10

- A ⏵ button beside each table's Audio plays it in the window (⏹ stops it), one at a time, through the default sound device. Tables with a clip already recorded but not yet installed can be previewed the same way. Files the built-in decoders can't read open in the default player instead.

## 0.1.0-beta.9

- Same code as beta.8, now reporting its own version (beta.8's exe still said 0.1.0-beta.7).

## 0.1.0-beta.8

- **Music for tables without a ROM** (originals, EM tables, and ROM tables whose zip isn't there), taken from the table's own files: altsound music, files the script plays (`PlayMusic`, or a music folder or song list it builds), a sound stored in the .vpx that the script loops or that's named like music, and the music folders of its PuP pack (`Music`, `audiobg`, `audioattract`...). Each goes through the same trimming, normalising and static check as a recording.
- A ROM table whose recording only gives a start jingle falls back to its altsound music (also under another revision's name, such as lah_112 for lah_113) or a PuP pack named after the ROM. Starship Troopers and Last Action Hero now get real music this way.
- libpinmame is needed only when a ROM is to be recorded.
- The one-time move of data from `%LOCALAPPDATA%` is gone: data lives beside the exe, with AppData only as the fallback when that folder can't be written.

## 0.1.0-beta.7

- The "parent ROM set not found" message is now a note that says when it matters: only if the ROM's own zip isn't a full set (PinMAME would then refuse to start it).

## 0.1.0-beta.6

- Everything the tool keeps (recorded clips, "no music" verdicts, removed audio batches, the log and the GUI's settings) now lives in a `data` folder beside the exe instead of `%LOCALAPPDATA%\vp-audio-extract`. On first run, data from earlier versions is moved over, so Restore still finds earlier batches. If the exe moves to another folder later, the data follows it. It falls back to AppData only when the exe's folder can't be written (Program Files, say).
- Review fixes from beta.5: a short fallback clip survives a failed retry; switch presses are latched so a busy PC can't miss Start; cached clips are dropped only for "no music"; `Rem` comments are stripped.

## 0.1.0-beta.5

- Mechanisms the table script sets up (`cvpmMech`, such as The Addams Family's Thing or Starship Troopers' warrior bug) are handed to PinMAME to simulate, and the script's `HandleMechanics` value is used.
- Recordings start from the switch states the table's init code sets. With this, Jurassic Park, Monster Bash and Safe Cracker now record full music.
- A clip needs 10 s of real sound, and it is never mostly static.

//! Turning a recorded WAV into the media file. MP3 by default: it's what
//! Popper's Audio channel and VPin Studio use. Order of encoders:
//! ffmpeg (`--ffmpeg`, Popper's own copy, or PATH) for mp3 or ogg, then
//! Windows' built-in Media Foundation MP3 encoder (Windows 8+), and if
//! neither works the WAV itself, which Popper plays too.

#[cfg(windows)]
use crate::wav;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A clip is at most a couple of minutes: an encode this slow has hung.
const ENCODE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Mp3,
    Ogg,
    Wav,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Mp3 => "mp3",
            Format::Ogg => "ogg",
            Format::Wav => "wav",
        }
    }
}

/// ffmpeg to use: `explicit`, else one shipped with Popper, else on PATH.
pub fn find_ffmpeg(explicit: Option<&Path>, popper: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.is_file().then(|| p.to_path_buf());
    }
    let exe = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let shipped = popper
        .into_iter()
        .flat_map(|d| [d.join("Recordings").join(exe), d.join(exe)]);
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|p| {
        std::env::split_paths(&p)
            .filter(|d| d.is_absolute())
            .map(|d| d.join(exe))
            .collect::<Vec<_>>()
    });
    shipped.chain(on_path).find(|p| p.is_file())
}

/// Encodes `wav_in` to `out_stem.<ext>`; returns the file written, whose
/// extension says what it became (wav when no encoder could do the format).
pub fn encode(
    wav_in: &Path,
    out_stem: &Path,
    format: Format,
    ffmpeg: Option<&Path>,
) -> Result<PathBuf> {
    let target = out_stem.with_extension(format.ext());
    // Everything is written under a `.part.<ext>` name and renamed once
    // complete: a process killed mid-encode can never leave a partial file
    // under the final name, where it would later pass for a clip.
    let part = part_name(out_stem, format.ext());
    let _ = std::fs::remove_file(&part);
    if format == Format::Wav {
        return copy_into_place(wav_in, &part, &target);
    }
    if let Some(ff) = ffmpeg {
        match with_ffmpeg(ff, wav_in, &part, format) {
            Ok(()) => return finish(&part, &target),
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                log::warn!("ffmpeg couldn't encode {}: {e:#}", target.display())
            }
        }
    }
    if format == Format::Mp3 {
        match media_foundation_mp3(wav_in, &part) {
            Ok(()) => return finish(&part, &target),
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                log::warn!(
                    "Media Foundation couldn't encode {}: {e:#}",
                    target.display()
                )
            }
        }
    }
    let fallback = out_stem.with_extension("wav");
    log::warn!(
        "no {} encoder worked; keeping {} as WAV",
        format.ext(),
        fallback.display()
    );
    copy_into_place(wav_in, &part_name(out_stem, "wav"), &fallback)
}

/// `<stem>.part.<ext>`: the extension stays last so encoders still pick the
/// container from it, and the cache's prune (`<rom>.` prefix) removes it.
fn part_name(out_stem: &Path, ext: &str) -> PathBuf {
    let mut name = out_stem.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".part.{ext}"));
    out_stem.with_file_name(name)
}

fn copy_into_place(from: &Path, part: &Path, target: &Path) -> Result<PathBuf> {
    let _ = std::fs::remove_file(part);
    if let Err(e) = std::fs::copy(from, part) {
        let _ = std::fs::remove_file(part);
        return Err(e).with_context(|| format!("writing {}", part.display()));
    }
    finish(part, target)
}

fn finish(part: &Path, target: &Path) -> Result<PathBuf> {
    let _ = std::fs::remove_file(target);
    if let Err(e) = std::fs::rename(part, target) {
        let _ = std::fs::remove_file(part);
        return Err(e).with_context(|| format!("renaming to {}", target.display()));
    }
    Ok(target.to_path_buf())
}

/// Demuxers ffmpeg may use on input: the audio and music-video formats
/// this tool reads. Leaves out playlists (hls, concat) and the like, which
/// a crafted file could use to make ffmpeg open other paths, such as a
/// `\\host\share` UNC path (and so send the user's NTLM hash).
const INPUT_FORMATS: &str = "wav,w64,mp3,ogg,flac,aac,mov,matroska,avi,flv,asf,mpegts,mpeg";

/// Options to put before `-i`: only local files, only [`INPUT_FORMATS`].
/// Empty for an ffmpeg too old to know them (checked once per ffmpeg),
/// which would otherwise refuse every file. When the check itself can't
/// run (ffmpeg won't start, or hangs), the options are used and it is
/// tried again next time.
pub fn input_limits(ff: &Path) -> Vec<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static KNOWN: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let known = KNOWN.get_or_init(Default::default);
    let cached = known
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(ff)
        .copied();
    let ok = cached.unwrap_or_else(|| match limits_supported(ff) {
        Some(ok) => {
            if !ok {
                log::warn!(
                    "{} doesn't take -protocol_whitelist/-format_whitelist; reading files without them",
                    ff.display()
                );
            }
            known
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(ff.to_path_buf(), ok);
            ok
        }
        None => true,
    });
    if ok {
        [
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            INPUT_FORMATS,
        ]
        .map(String::from)
        .to_vec()
    } else {
        Vec::new()
    }
}

/// Whether `ff` accepts the options of [`input_limits`]: ffmpeg rejects
/// an option it doesn't know before acting on `-version`. None when that
/// can't be told (it won't start, or doesn't answer in 15 s).
fn limits_supported(ff: &Path) -> Option<bool> {
    let mut cmd = Command::new(ff);
    cmd.args(["-hide_banner", "-loglevel", "error"])
        .args(["-protocol_whitelist", "file", "-format_whitelist", "wav"])
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    crate::record::kill_with_us(&child);
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Some(st.success()),
            Ok(None) if started.elapsed() < Duration::from_secs(15) => {
                std::thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod limits_tests {
    use super::*;

    /// Only where an ffmpeg is on PATH (not on CI): the options are taken,
    /// and a playlist is refused while ordinary audio still reads.
    #[test]
    fn ffmpeg_takes_the_limits_and_refuses_playlists() {
        let Some(ff) = std::env::var_os("PATH").and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| {
                    d.join(if cfg!(windows) {
                        "ffmpeg.exe"
                    } else {
                        "ffmpeg"
                    })
                })
                .find(|f| f.is_file())
        }) else {
            return;
        };
        assert_eq!(limits_supported(&ff), Some(true));
        let dir = tempfile::tempdir().unwrap();
        let wav_path = dir.path().join("seg.wav");
        let pcm = crate::wav::Pcm {
            samples: vec![0; 44_100 * 2],
            channels: 2,
            rate: 44_100,
        };
        crate::wav::write(&wav_path, &pcm).unwrap();
        let list = dir.path().join("list.m3u8");
        std::fs::write(
            &list,
            format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{}\n#EXT-X-ENDLIST\n",
                wav_path.display()
            ),
        )
        .unwrap();
        let reads = |input: &Path| {
            Command::new(&ff)
                .args(["-hide_banner", "-loglevel", "quiet", "-nostdin", "-y"])
                .args(input_limits(&ff))
                .arg("-i")
                .arg(input)
                .args(["-f", "null", "-"])
                .status()
                .unwrap()
                .success()
        };
        assert!(reads(&wav_path));
        assert!(!reads(&list));
    }
}

fn with_ffmpeg(ff: &Path, wav_in: &Path, out: &Path, format: Format) -> Result<()> {
    let codec: &[&str] = match format {
        Format::Mp3 => &["-codec:a", "libmp3lame", "-b:a", "192k"],
        Format::Ogg => &["-codec:a", "libvorbis", "-q:a", "5"],
        Format::Wav => &[],
    };
    let mut cmd = Command::new(ff);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(input_limits(ff))
        .arg("-i")
        .arg(wav_in)
        .args(codec)
        .arg(out);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("running {}", ff.display()))?;
    crate::record::kill_with_us(&child);
    // stderr is drained on a thread so a chatty ffmpeg can't block on it.
    let mut err_pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = std::io::Read::read_to_string(p, &mut s);
        }
        s
    });
    let started = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if started.elapsed() > ENCODE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("ffmpeg took over {} s", ENCODE_TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stderr = reader.join().unwrap_or_default();
    if !status.success() {
        bail!("{}", stderr.trim());
    }
    check_written(out)
}

fn check_written(out: &Path) -> Result<()> {
    match std::fs::metadata(out) {
        Ok(m) if m.len() > 1024 => Ok(()),
        _ => {
            let _ = std::fs::remove_file(out);
            bail!("{} came out empty", out.display())
        }
    }
}

#[cfg(not(windows))]
fn media_foundation_mp3(_wav_in: &Path, _out: &Path) -> Result<()> {
    bail!("Media Foundation is Windows-only")
}

/// Windows' own MP3 encoder through a Media Foundation sink writer (the
/// container is chosen from the `.mp3` extension). It takes 32, 44.1 or
/// 48 kHz, which is what PinMAME delivers.
#[cfg(windows)]
fn media_foundation_mp3(wav_in: &Path, out: &Path) -> Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    let pcm = wav::read(wav_in)?;
    if ![32000, 44100, 48000].contains(&pcm.rate) {
        bail!("{} Hz isn't a rate the MP3 encoder takes", pcm.rate);
    }
    let channels = pcm.channels as u32;
    if !(1..=2).contains(&channels) {
        bail!("the MP3 encoder takes mono or stereo, not {channels} channels");
    }
    let block = channels * 2;
    let _ = std::fs::remove_file(out);

    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let started = MFStartup(MF_VERSION, MFSTARTUP_FULL).context("MFStartup");
        let result = started.and_then(|()| {
            let r = (|| -> Result<()> {
                let writer = MFCreateSinkWriterFromURL(&HSTRING::from(out.as_os_str()), None, None)
                    .context("creating the MP3 writer")?;

                let out_type = mp3_output_type(pcm.rate, channels)?;
                let stream = writer.AddStream(&out_type).context("MP3 output type")?;

                let in_type = MFCreateMediaType()?;
                in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, pcm.rate)?;
                in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
                in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block)?;
                in_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, pcm.rate * block)?;
                in_type.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
                writer
                    .SetInputMediaType(stream, &in_type, None)
                    .context("PCM input type")?;
                writer.BeginWriting()?;

                // Half-second samples; times in 100 ns units.
                let frames_per_chunk = (pcm.rate / 2) as usize;
                let mut written_frames: u64 = 0;
                for chunk in pcm.samples.chunks(frames_per_chunk * channels as usize) {
                    let bytes = chunk.len() * 2;
                    let buffer = MFCreateMemoryBuffer(bytes as u32)?;
                    let mut data = std::ptr::null_mut();
                    buffer.Lock(&mut data, None, None)?;
                    std::ptr::copy_nonoverlapping(chunk.as_ptr() as *const u8, data, bytes);
                    buffer.Unlock()?;
                    buffer.SetCurrentLength(bytes as u32)?;
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&buffer)?;
                    let frames = (chunk.len() / channels as usize) as u64;
                    sample.SetSampleTime((written_frames * 10_000_000 / pcm.rate as u64) as i64)?;
                    sample.SetSampleDuration((frames * 10_000_000 / pcm.rate as u64) as i64)?;
                    writer.WriteSample(stream, &sample)?;
                    written_frames += frames;
                }
                writer.Finalize().context("finishing the MP3")?;
                Ok(())
            })();
            let _ = MFShutdown();
            r
        });
        if com {
            CoUninitialize();
        }
        result?;
    }
    check_written(out)
}

/// The encoder's own output type for this rate and channel count, at the
/// bitrate nearest 192 kbps (mono tops out lower). A hand-built type is the
/// fallback when the encoder can't be asked.
#[cfg(windows)]
unsafe fn mp3_output_type(
    rate: u32,
    channels: u32,
) -> Result<windows::Win32::Media::MediaFoundation::IMFMediaType> {
    use windows::core::Interface;
    use windows::Win32::Media::MediaFoundation::*;
    const WANT: u32 = 192_000 / 8;
    let flags = (MFT_ENUM_FLAG_ALL.0 & !MFT_ENUM_FLAG_FIELDOFUSE.0) as u32;
    let mut best: Option<(u32, IMFMediaType)> = None;
    if let Ok(types) =
        unsafe { MFTranscodeGetAudioOutputAvailableTypes(&MFAudioFormat_MP3, flags, None) }
    {
        for i in 0..unsafe { types.GetElementCount() }.unwrap_or(0) {
            let Ok(t) = unsafe { types.GetElement(i) }.and_then(|u| u.cast::<IMFMediaType>())
            else {
                continue;
            };
            let get = |k| unsafe { t.GetUINT32(k) }.unwrap_or(0);
            if get(&MF_MT_AUDIO_SAMPLES_PER_SECOND) != rate
                || get(&MF_MT_AUDIO_NUM_CHANNELS) != channels
            {
                continue;
            }
            let diff = get(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND).abs_diff(WANT);
            if best.as_ref().is_none_or(|(d, _)| diff < *d) {
                best = Some((diff, t));
            }
        }
    }
    if let Some((_, t)) = best {
        return Ok(t);
    }
    let t = unsafe { MFCreateMediaType() }?;
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_MP3)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
        t.SetUINT32(
            &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
            if channels == 1 { 128_000 / 8 } else { WANT },
        )?;
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav;

    #[test]
    fn wav_format_is_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let w = dir.path().join("in.wav");
        wav::write(
            &w,
            &wav::Pcm {
                samples: vec![0; 100],
                channels: 1,
                rate: 44100,
            },
        )
        .unwrap();
        let out = encode(&w, &dir.path().join("clip"), Format::Wav, None).unwrap();
        assert_eq!(out.extension().unwrap(), "wav");
        assert_eq!(std::fs::read(out).unwrap(), std::fs::read(&w).unwrap());
        // Nothing is left under a part name.
        assert!(!dir.path().join("clip.part.wav").exists());
        assert_eq!(
            part_name(&dir.path().join("rom-60s"), "mp3"),
            dir.path().join("rom-60s.part.mp3")
        );
    }

    #[test]
    fn missing_explicit_ffmpeg_is_none() {
        assert!(find_ffmpeg(Some(Path::new("/no/such/ffmpeg")), None).is_none());
    }

    /// Runs only where ffmpeg is installed.
    #[test]
    fn ffmpeg_mp3_when_available() {
        let Some(ff) = find_ffmpeg(None, None) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let w = dir.path().join("in.wav");
        let samples = (0..44100 * 2)
            .map(|i| ((i as f64 * 0.05).sin() * 8000.0) as i16)
            .collect();
        wav::write(
            &w,
            &wav::Pcm {
                samples,
                channels: 2,
                rate: 44100,
            },
        )
        .unwrap();
        let out = encode(&w, &dir.path().join("clip"), Format::Mp3, Some(&ff)).unwrap();
        assert_eq!(out.extension().unwrap(), "mp3");
    }
}

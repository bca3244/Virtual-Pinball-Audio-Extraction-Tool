//! The fallback libpinmame: when Visual Pinball's own copy can't be found,
//! the official PinMAME team build is downloaded from its GitHub release and
//! unpacked, whole and unchanged, into `<data>\pinmame\<tag>\`.
//!
//! It is downloaded rather than shipped with this tool because PinMAME's
//! license (part BSD-3, part the older MAME license) allows it to be passed
//! on only in its original archive. The release is pinned: the zip must
//! match [`SHA256`] or nothing is unpacked.

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The PinMAME release used (its libpinmame API matches `pinmame.rs`).
pub const TAG: &str = "3.7.0-477-6589fc5";
/// The official Windows x64 build of that release.
pub const URL: &str = "https://github.com/vpinball/pinmame/releases/download/v3.7.0-477-6589fc5/libpinmame-3.7.0-477-6589fc5-win-x64.zip";
/// SHA-256 of that zip, as GitHub lists it for the release asset.
pub const SHA256: &str = "a0d6d3672cbddedf4a32dffc99ae3157fb6afdaeec8ed2a92d4a2721206f14d3";
/// Where PinMAME's source (and license) can be found.
pub const SOURCE: &str = "https://github.com/vpinball/pinmame";

/// More than the zip (53 MB) or everything in it should ever be.
const MAX_ZIP_BYTES: u64 = 200 << 20;
const MAX_UNPACKED_BYTES: u64 = 600 << 20;

/// `<data>\pinmame\<tag>`: where the download is unpacked.
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("pinmame").join(TAG)
}

/// The downloaded libpinmame, if it's there.
pub fn installed(data_dir: &Path) -> Option<PathBuf> {
    let d = dir(data_dir);
    crate::record::PINMAME_NAMES
        .iter()
        .map(|n| d.join(n))
        .find(|p| p.is_file())
}

/// Downloads and unpacks the pinned release (unless it's already there) and
/// returns its DLL. `cancel`, when set, stops the download.
pub fn ensure(data_dir: &Path, cancel: Option<&AtomicBool>) -> Result<PathBuf> {
    if let Some(p) = installed(data_dir) {
        return Ok(p);
    }
    let parent = data_dir.join("pinmame");
    std::fs::create_dir_all(&parent).with_context(|| format!("creating {}", parent.display()))?;
    sweep_leftovers(&parent);
    log::info!("libpinmame not found: downloading the official PinMAME {TAG} build ({URL})");
    // Names of this process's own, so two downloads at once (the window and
    // the command line) can't write into each other's files.
    let unique = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let zip_path = parent.join(format!("libpinmame-{TAG}-win-x64.{unique}.part"));
    let scratch = parent.join(format!("{TAG}.{unique}.partial"));
    let result = download_and_unpack(&zip_path, &scratch, cancel);
    let _ = std::fs::remove_file(&zip_path);
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(e);
    }
    let dest = dir(data_dir);
    if let Err(e) = std::fs::rename(&scratch, &dest) {
        // Another download got there first: use that one.
        if let Some(p) = installed(data_dir) {
            let _ = std::fs::remove_dir_all(&scratch);
            return Ok(p);
        }
        // A folder left without its DLL (deleted, quarantined): replace it.
        let _ = std::fs::remove_dir_all(&dest);
        if let Err(e2) = std::fs::rename(&scratch, &dest) {
            let _ = std::fs::remove_dir_all(&scratch);
            return Err(e2).with_context(|| {
                format!(
                    "moving {} to {} (first try: {e})",
                    scratch.display(),
                    dest.display()
                )
            });
        }
    }
    let dll = installed(data_dir)
        .with_context(|| format!("the PinMAME {TAG} download has no libpinmame DLL in it"))?;
    log::info!("libpinmame: downloaded to {}", dll.display());
    Ok(dll)
}

/// Removes downloads and unpacks a killed process left behind (a day old,
/// so never one that is still running).
fn sweep_leftovers(parent: &Path) {
    let Ok(rd) = std::fs::read_dir(parent) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".part") || name.ends_with(".partial")) {
            continue;
        }
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(24 * 60 * 60));
        if old {
            let p = e.path();
            let _ = std::fs::remove_file(&p).or_else(|_| std::fs::remove_dir_all(&p));
        }
    }
}

/// Downloads the zip into `zip_path`, checks its hash, and unpacks it into
/// `scratch` from the same open file that was hashed.
fn download_and_unpack(zip_path: &Path, scratch: &Path, cancel: Option<&AtomicBool>) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(zip_path)
        .with_context(|| format!("creating {}", zip_path.display()))?;
    download(&mut file, cancel)?;
    file.seek(SeekFrom::Start(0))?;
    unpack(file, scratch)
}

fn download(file: &mut std::fs::File, cancel: Option<&AtomicBool>) -> Result<()> {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_global(Some(Duration::from_secs(30 * 60)))
        .user_agent(concat!("vp-audio-extract/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let resp = agent
        .get(URL)
        .call()
        .with_context(|| format!("downloading {URL}"))?;
    let mut body = resp
        .into_body()
        .into_with_config()
        .limit(MAX_ZIP_BYTES)
        .reader();
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            bail!("the libpinmame download was cancelled");
        }
        let n = body
            .read(&mut buf)
            .with_context(|| format!("downloading {URL}"))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        file.write_all(&buf[..n])
            .context("writing the PinMAME download")?;
    }
    file.flush()?;
    let got = hex(&hash.finalize());
    ensure!(
        got == SHA256,
        "the PinMAME download isn't the official {TAG} build (SHA-256 {got}, expected {SHA256}); nothing was installed"
    );
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Unpacks every file of the zip into `scratch` (moved into place only once
/// whole, so a half-unpacked copy is never used).
fn unpack(file: std::fs::File, scratch: &Path) -> Result<()> {
    std::fs::create_dir_all(scratch).with_context(|| format!("creating {}", scratch.display()))?;
    let mut zip = zip::ZipArchive::new(file).context("reading the PinMAME zip")?;
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            bail!("the PinMAME zip has an unsafe path: {:?}", entry.name());
        };
        let out = scratch.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
            continue;
        }
        if !entry.is_file() {
            continue;
        }
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).with_context(|| format!("creating {}", p.display()))?;
        }
        let mut f =
            std::fs::File::create(&out).with_context(|| format!("creating {}", out.display()))?;
        let left = MAX_UNPACKED_BYTES.saturating_sub(total);
        let n = std::io::copy(&mut (&mut entry).take(left + 1), &mut f)
            .with_context(|| format!("unpacking {}", out.display()))?;
        total += n;
        ensure!(
            total <= MAX_UNPACKED_BYTES,
            "the PinMAME zip unpacks too large"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_release_is_consistent() {
        assert_eq!(SHA256.len(), 64);
        assert!(SHA256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(URL.starts_with("https://github.com/vpinball/pinmame/releases/download/"));
        assert!(URL.contains(&format!("/v{TAG}/libpinmame-{TAG}-win-x64.zip")));
    }

    #[test]
    fn installed_finds_the_unpacked_dll() {
        let d = tempfile::tempdir().unwrap();
        assert!(installed(d.path()).is_none());
        std::fs::create_dir_all(dir(d.path())).unwrap();
        std::fs::write(dir(d.path()).join("pinmame64.dll"), b"x").unwrap();
        assert_eq!(
            installed(d.path()),
            Some(dir(d.path()).join("pinmame64.dll"))
        );
    }

    #[test]
    fn unpack_keeps_every_file_and_rejects_escapes() {
        let d = tempfile::tempdir().unwrap();
        let zp = d.path().join("a.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            w.start_file("pinmame64.dll", o).unwrap();
            w.write_all(b"dll").unwrap();
            w.start_file("license.txt", o).unwrap();
            w.write_all(b"lic").unwrap();
            w.finish().unwrap();
        }
        let parent = d.path().join("pinmame");
        unpack(std::fs::File::open(&zp).unwrap(), &parent.join(TAG)).unwrap();
        assert_eq!(
            std::fs::read(parent.join(TAG).join("license.txt")).unwrap(),
            b"lic"
        );
        assert!(installed(d.path()).is_some());

        let bad = d.path().join("b.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&bad).unwrap());
            w.start_file("../evil.dll", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"x").unwrap();
            w.finish().unwrap();
        }
        assert!(unpack(std::fs::File::open(&bad).unwrap(), &d.path().join("x")).is_err());
        assert!(!d.path().join("evil.dll").exists());
    }
}

//! VPMU (VPMUnleashed): a PinMAME fork that runs Stern SPIKE 2, Chicago
//! Gaming and Pedretti Gaming machines as a VPX 10.9 plugin of its own.
//! Its `vpmu64.dll` exports the libpinmame C API with the same
//! `PinmameConfig`, so these tables are recorded as any other ROM, with
//! that DLL in place of PinMAME's.
//!
//! What differs: a table makes `VPMU.Controller` (not VPinMAME's), the
//! SPIKE 2 and Pulp Fiction system scripts (`spike2.vbs`, `cgc.vbs`) live
//! inside the plugin, so their cabinet switches come from [`cabinet`]
//! here, the sets are multi-GB zips that are read where they are (see
//! [`crate::pinmame`]), and a blank NVRAM opens Stern's Guided Setup, so a
//! copy of the cabinet's own NVRAM is tried first.

use std::path::{Path, PathBuf};

use crate::pinmame::CabinetSwitches;

/// The emulator's file name.
pub const DLL: &str = "vpmu64.dll";

/// Whether a table script runs on VPMU: it makes VPMU's controller, or
/// loads a system script only VPMU has.
pub fn is_vpmu_script(script: &str) -> bool {
    script.lines().any(|raw| {
        let line = crate::vpx::code(raw).to_ascii_lowercase();
        line.contains("\"vpmu.controller\"")
            || line.contains("\"spike2.vbs\"")
            || line.contains("\"cgc.vbs\"")
    })
}

/// Whether a VPMU table's system script is one the plugin holds (SPIKE 2,
/// Pulp Fiction): it loads none from disk, or only a stub of one. The
/// Chicago Gaming and Pedretti remakes load `WPC.VBS` / `S11.VBS` instead
/// and behave as those machines do.
pub fn uses_builtin_script(script: &str) -> bool {
    is_vpmu_script(script)
        && crate::vpx::core_script_name(script).is_none_or(|n| builtin_core_script(&n))
}

/// Whether the system script the table loads, if any, is one VPMU holds
/// itself (the files on disk are only stubs).
pub fn builtin_core_script(name: &str) -> bool {
    name.eq_ignore_ascii_case("spike2.vbs") || name.eq_ignore_ascii_case("cgc.vbs")
}

/// The coin and Start switches of a VPMU set whose system script is built
/// into the plugin, as its `spike2.vbs` / `cgc.vbs` pick them: SPIKE 2 by
/// title (the set's name before `_`), a Home Edition (set ending in `e`)
/// with no coin switch and its own Start. `None` for a set that loads
/// `WPC.VBS` or `S11.VBS` (the Chicago Gaming and Pedretti remakes): those
/// scripts are read from disk as usual.
pub fn cabinet(set: &str) -> Option<CabinetSwitches> {
    let set = set.to_ascii_lowercase();
    let title = set.split('_').next().unwrap_or("");
    let home = set.ends_with('e') && set.contains('_');
    let (coin, start) = match title {
        "jpark" if home => (None, 66),
        "swars" if home => (None, 56),
        "aero" | "jpark" | "swars" | "beatles" | "rush" | "iron" | "godzilla" | "aiq" => {
            (Some(76), 73)
        }
        "dpool" | "tmnt" | "mando" => (Some(86), 83),
        "dnd" | "kkong" | "munsters" | "stle" | "stp" | "mtlr" | "jw" | "jaws" | "uxm" => {
            (Some(96), 93)
        }
        "gotg" => (Some(90), 84),
        "ff" | "bksor" | "ehoh" | "venom" | "jb007" => (Some(106), 103),
        "bm66" => (Some(85), 82),
        "jb60" => (Some(101), 98),
        "lz" => (Some(91), 88),
        // cgc.vbs: Pulp Fiction.
        "pulpf" => (Some(72), 65),
        _ => return None,
    };
    Some(CabinetSwitches {
        coin,
        start: Some(start),
    })
}

/// The switches that say where a VPMU machine's balls are at rest (trough
/// and ball locks), by title, in the service manual's numbers. For tables
/// whose script doesn't show them: Dungeons & Dragons' uses numbers of its
/// own that it translates at run time, Jurassic Park's computes them in a
/// loop. Without them the ROM finds no balls and won't start a game. Empty
/// for a title not known here.
pub fn ball_switches(set: &str) -> &'static [i32] {
    let set = set.to_ascii_lowercase();
    // A Home Edition is another machine with switches of its own.
    if set.contains('_') && set.ends_with('e') {
        return &[];
    }
    match set.split('_').next().unwrap_or("") {
        // Trough, and the balls held behind the dragon.
        "dnd" => &[15, 16, 17, 18, 19, 20, 45, 46, 47],
        "jpark" => &[15, 16, 17, 18, 19, 20],
        _ => &[],
    }
}

/// `%APPDATA%\VPinballX\<version>\plugins\vpmu`, newest version first.
fn appdata_plugin_dirs() -> Vec<PathBuf> {
    let Some(root) = std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("VPinballX")) else {
        return Vec::new();
    };
    let mut versions: Vec<(Vec<u32>, PathBuf)> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let v: Option<Vec<u32>> = name.split('.').map(|p| p.parse().ok()).collect();
            Some((v?, e.path()))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions
        .into_iter()
        .map(|(_, p)| p.join("plugins").join("vpmu"))
        .collect()
}

/// VPMU's emulator: in the VPX program folder's `plugins\vpmu` (VPX loads
/// that one first), else in the user's VPX folder, where VPMU's installer
/// puts it.
pub fn find_dll(vpx_dirs: &[PathBuf]) -> Option<PathBuf> {
    vpx_dirs
        .iter()
        .map(|d| d.join("plugins").join("vpmu"))
        .chain(appdata_plugin_dirs())
        .map(|d| d.join(DLL))
        .find(|p| p.is_file())
}

/// Whether `dll` is VPMU's emulator, by its file name.
pub fn is_vpmu_dll(dll: &Path) -> bool {
    dll.file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(DLL))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_vpmu_tables() {
        let s = "Set Controller = CreateObject(\"VPMU.Controller\") : Controller.GameName = cGameName\n";
        assert!(is_vpmu_script(s));
        assert!(is_vpmu_script("LoadVPMALT \"\", \"spike2.vbs\", 3.61\n"));
        assert!(is_vpmu_script(
            "Function VPMUController() : Set VPMUController = CreateObject(\"VPMU.Controller\") : End Function\nLoadVPMALT \"\", \"WPC.VBS\", 3.60\n"
        ));
        assert!(!is_vpmu_script("LoadVPM \"01560000\", \"WPC.VBS\", 3.26\n"));
        assert!(!is_vpmu_script(
            "' Set Controller = CreateObject(\"VPMU.Controller\")\nLoadVPM \"\", \"sam.vbs\", 3.10\n"
        ));
    }

    #[test]
    fn cabinet_by_title() {
        let jp = cabinet("jpark_116h").unwrap();
        assert_eq!((jp.coin, jp.start), (Some(76), Some(73)));
        let jp_home = cabinet("jpark_105e").unwrap();
        assert_eq!((jp_home.coin, jp_home.start), (None, Some(66)));
        let dp = cabinet("DPOOL_116").unwrap();
        assert_eq!((dp.coin, dp.start), (Some(86), Some(83)));
        assert_eq!(cabinet("jw_102").unwrap().start, Some(93));
        assert_eq!(cabinet("godzilla_116h").unwrap().coin, Some(76));
        assert_eq!(cabinet("ff_105").unwrap().coin, Some(106));
        assert_eq!(cabinet("bm66_114h").unwrap().coin, Some(85));
        assert_eq!(cabinet("jb60_111h").unwrap().start, Some(98));
        assert_eq!(cabinet("lz_122").unwrap().start, Some(88));
        assert_eq!(cabinet("pulpf_102").unwrap().start, Some(65));
        // The WPC remakes load WPC.VBS from disk.
        assert!(cabinet("afmr_100").is_none());
        assert!(cabinet("mmr_300").is_none());
    }

    #[test]
    fn ball_switches_by_title() {
        assert_eq!(ball_switches("dnd_111h")[..6], [15, 16, 17, 18, 19, 20]);
        assert_eq!(ball_switches("JPARK_116H"), [15, 16, 17, 18, 19, 20]);
        assert!(ball_switches("jpark_105e").is_empty());
        assert!(ball_switches("godzilla_116h").is_empty());
    }

    #[test]
    fn builtin_or_wpc() {
        let spike = "Set Controller = CreateObject(\"VPMU.Controller\") : Controller.GameName = cGameName\n";
        assert!(uses_builtin_script(spike));
        assert!(uses_builtin_script(
            "LoadVPMALT \"\", \"spike2.vbs\", 3.61\n"
        ));
        let afm = "Function VPMUController() : Set VPMUController = CreateObject(\"VPMU.Controller\") : End Function\nLoadVPMALT \"\", \"WPC.VBS\", 3.60\n";
        assert!(!uses_builtin_script(afm));
        assert!(!uses_builtin_script(
            "LoadVPM \"01560000\", \"WPC.VBS\", 3.26\n"
        ));
    }

    #[test]
    fn builtin_scripts() {
        assert!(builtin_core_script("Spike2.vbs"));
        assert!(builtin_core_script("cgc.vbs"));
        assert!(!builtin_core_script("WPC.VBS"));
    }

    #[test]
    fn dll_name() {
        assert!(is_vpmu_dll(&Path::new("vpmu").join("VPMU64.dll")));
        assert!(!is_vpmu_dll(&Path::new("pinmame").join("pinmame64.dll")));
    }
}

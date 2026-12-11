//! Font discovery. Linux: `fc-match` (fontconfig) on cache miss only, never before the
//! first frame except when the cache is missing. Other OSes: fixed system font paths.

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaceRef {
    pub path: PathBuf,
    pub index: u32,
}

/// Paths for Regular, Bold, Italic, BoldItalic, Mono, MonoBold in that order.
pub fn resolve(sans: &str, mono: &str) -> Result<[FaceRef; 6], String> {
    imp::resolve(sans, mono)
}

/// Fallback faces for emoji, CJK, symbols. Slow; call on a worker thread.
pub fn fallbacks() -> Vec<FaceRef> {
    let mut out: Vec<FaceRef> = Vec::new();
    for f in imp::fallbacks() {
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

#[cfg(target_os = "linux")]
mod imp {
    use super::FaceRef;
    use std::path::PathBuf;
    use std::process::Command;

    /// Ask fontconfig for the best file for each pattern, in one fc-match call per pattern.
    fn fc_match(pattern: &str) -> Option<FaceRef> {
        let out = Command::new("fc-match").arg("-f").arg("%{file}\t%{index}\n").arg(pattern).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8(out.stdout).ok()?;
        let line = s.lines().next()?;
        let (file, index) = line.split_once('\t')?;
        if file.is_empty() {
            return None;
        }
        Some(FaceRef { path: PathBuf::from(file), index: index.trim().parse().unwrap_or(0) })
    }

    pub fn resolve(sans: &str, mono: &str) -> Result<[FaceRef; 6], String> {
        let pats = [
            sans.to_string(),
            format!("{sans}:bold"),
            format!("{sans}:italic"),
            format!("{sans}:bold:italic"),
            mono.to_string(),
            format!("{mono}:bold"),
        ];
        // Run the six fc-match processes in parallel: each costs ~20-30 ms of fontconfig init.
        let handles: Vec<_> = pats.into_iter().map(|p| std::thread::spawn(move || fc_match(&p))).collect();
        let res: Vec<Option<FaceRef>> = handles.into_iter().map(|h| h.join().ok().flatten()).collect();
        let regular = res[0].clone().ok_or_else(|| format!("fc-match found no font for '{sans}'"))?;
        let mono_r = res[4].clone().unwrap_or_else(|| regular.clone());
        let pick = |i: usize, dflt: &FaceRef| res[i].clone().unwrap_or_else(|| dflt.clone());
        Ok([regular.clone(), pick(1, &regular), pick(2, &regular), pick(3, &regular), mono_r.clone(), pick(5, &mono_r)])
    }

    pub fn fallbacks() -> Vec<FaceRef> {
        const PATS: [&str; 8] = [
            "emoji:color=true",
            "Noto Color Emoji",
            "sans-serif:lang=ja",
            "sans-serif:lang=zh",
            "sans-serif:lang=ko",
            "Noto Sans Symbols2",
            "Noto Sans Symbols",
            "DejaVu Sans",
        ];
        let handles: Vec<_> = PATS.iter().map(|p| std::thread::spawn(move || fc_match(p))).collect();
        handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    //! Best effort: fixed well-known paths. The first existing candidate wins.
    use super::FaceRef;
    use std::path::PathBuf;

    fn first(cands: &[(&str, u32)]) -> Option<FaceRef> {
        cands
            .iter()
            .map(|&(p, i)| FaceRef { path: PathBuf::from(p), index: i })
            .find(|f| f.path.exists())
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    mod paths {
        // Helvetica.ttc: 0 Regular, 1 Bold, 2 Oblique, 3 BoldOblique. Menlo.ttc: 0 R, 1 B, 2 I, 3 BI.
        pub const REGULAR: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Helvetica.ttc", 0),
            ("/System/Library/Fonts/Supplemental/Arial.ttf", 0),
            ("/System/Library/Fonts/Core/Helvetica.ttc", 0),
        ];
        pub const BOLD: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Helvetica.ttc", 1),
            ("/System/Library/Fonts/Supplemental/Arial Bold.ttf", 0),
            ("/System/Library/Fonts/Core/Helvetica.ttc", 1),
        ];
        pub const ITALIC: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Helvetica.ttc", 2),
            ("/System/Library/Fonts/Supplemental/Arial Italic.ttf", 0),
            ("/System/Library/Fonts/Core/Helvetica.ttc", 2),
        ];
        pub const BOLD_ITALIC: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Helvetica.ttc", 3),
            ("/System/Library/Fonts/Supplemental/Arial Bold Italic.ttf", 0),
            ("/System/Library/Fonts/Core/Helvetica.ttc", 3),
        ];
        pub const MONO: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Menlo.ttc", 0),
            ("/System/Library/Fonts/Monaco.ttf", 0),
            ("/System/Library/Fonts/Core/Menlo.ttc", 0),
            ("/System/Library/Fonts/Core/Courier.ttc", 0),
        ];
        pub const MONO_BOLD: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Menlo.ttc", 1),
            ("/System/Library/Fonts/Core/Menlo.ttc", 1),
        ];
        pub const FALLBACKS: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Apple Color Emoji.ttc", 0),
            ("/System/Library/Fonts/Core/AppleColorEmoji.ttc", 0),
            ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
            ("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", 0),
            ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
            ("/System/Library/Fonts/Apple Symbols.ttf", 0),
            ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0),
        ];
    }

    #[cfg(target_os = "windows")]
    mod paths {
        pub const REGULAR: &[(&str, u32)] = &[("C:\\Windows\\Fonts\\segoeui.ttf", 0), ("C:\\Windows\\Fonts\\arial.ttf", 0)];
        pub const BOLD: &[(&str, u32)] = &[("C:\\Windows\\Fonts\\segoeuib.ttf", 0), ("C:\\Windows\\Fonts\\arialbd.ttf", 0)];
        pub const ITALIC: &[(&str, u32)] = &[("C:\\Windows\\Fonts\\segoeuii.ttf", 0), ("C:\\Windows\\Fonts\\ariali.ttf", 0)];
        pub const BOLD_ITALIC: &[(&str, u32)] = &[("C:\\Windows\\Fonts\\segoeuiz.ttf", 0), ("C:\\Windows\\Fonts\\arialbi.ttf", 0)];
        pub const MONO: &[(&str, u32)] = &[("C:\\Windows\\Fonts\\consola.ttf", 0), ("C:\\Windows\\Fonts\\cour.ttf", 0)];
        pub const MONO_BOLD: &[(&str, u32)] = &[("C:\\Windows\\Fonts\\consolab.ttf", 0), ("C:\\Windows\\Fonts\\courbd.ttf", 0)];
        pub const FALLBACKS: &[(&str, u32)] = &[
            ("C:\\Windows\\Fonts\\seguiemj.ttf", 0),
            ("C:\\Windows\\Fonts\\YuGothM.ttc", 0),
            ("C:\\Windows\\Fonts\\msyh.ttc", 0),
            ("C:\\Windows\\Fonts\\malgun.ttf", 0),
            ("C:\\Windows\\Fonts\\seguisym.ttf", 0),
        ];
    }

    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
    mod paths {
        // Other Unix (BSD): common fontconfig-less locations.
        pub const REGULAR: &[(&str, u32)] = &[
            ("/usr/local/share/fonts/noto/NotoSans-Regular.ttf", 0),
            ("/usr/local/share/fonts/dejavu/DejaVuSans.ttf", 0),
        ];
        pub const BOLD: &[(&str, u32)] = &[("/usr/local/share/fonts/noto/NotoSans-Bold.ttf", 0)];
        pub const ITALIC: &[(&str, u32)] = &[("/usr/local/share/fonts/noto/NotoSans-Italic.ttf", 0)];
        pub const BOLD_ITALIC: &[(&str, u32)] = &[("/usr/local/share/fonts/noto/NotoSans-BoldItalic.ttf", 0)];
        pub const MONO: &[(&str, u32)] = &[
            ("/usr/local/share/fonts/noto/NotoSansMono-Regular.ttf", 0),
            ("/usr/local/share/fonts/dejavu/DejaVuSansMono.ttf", 0),
        ];
        pub const MONO_BOLD: &[(&str, u32)] = &[("/usr/local/share/fonts/noto/NotoSansMono-Bold.ttf", 0)];
        pub const FALLBACKS: &[(&str, u32)] = &[("/usr/local/share/fonts/noto/NotoColorEmoji.ttf", 0)];
    }

    /// Font names are ignored here: only the platform defaults are known.
    pub fn resolve(_sans: &str, _mono: &str) -> Result<[FaceRef; 6], String> {
        let regular = first(paths::REGULAR).ok_or("no system font found")?;
        let mono = first(paths::MONO).unwrap_or_else(|| regular.clone());
        let or = |c: &[(&str, u32)], d: &FaceRef| first(c).unwrap_or_else(|| d.clone());
        Ok([
            regular.clone(),
            or(paths::BOLD, &regular),
            or(paths::ITALIC, &regular),
            or(paths::BOLD_ITALIC, &regular),
            mono.clone(),
            or(paths::MONO_BOLD, &mono),
        ])
    }

    pub fn fallbacks() -> Vec<FaceRef> {
        paths::FALLBACKS
            .iter()
            .map(|&(p, i)| FaceRef { path: PathBuf::from(p), index: i })
            .filter(|f| f.path.exists())
            .collect()
    }
}

/// Per-user cache directory (the font path cache lives in `<dir>/quire/fonts`).
pub fn cache_dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    #[cfg(target_os = "windows")]
    {
        env("LOCALAPPDATA")
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        env("HOME").map(|h| h.join("Library").join("Caches"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios")))]
    {
        env("XDG_CACHE_HOME").or_else(|| env("HOME").map(|h| h.join(".cache")))
    }
}

/// Installed font families as (name, is_monospace), sorted, for the settings font picker.
/// Blocking (fontconfig on Linux): call on a worker thread, never before the first frame.
#[allow(dead_code)] // SKELETON (view builder)
pub fn families() -> Vec<(String, bool)> {
    todo!()
}

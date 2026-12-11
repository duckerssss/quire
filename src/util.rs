//! Small helpers for main.rs: monotonic clock, startup tracing, PNG output, opening URLs.
//! Owned by the `main` builder.

use std::path::Path;
use std::sync::OnceLock;

/// CLOCK_MONOTONIC in nanoseconds. Same clock as Python's time.monotonic_ns on Linux and
/// macOS, so tools/bench.py can compare our timestamps with its own.
pub fn now_ns() -> u64 {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime only writes into the timespec we pass, which is a valid,
        // exclusively borrowed local. CLOCK_MONOTONIC is always supported on unix targets.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    }
    #[cfg(not(unix))]
    {
        // No shared clock with the bench script here; a process-relative clock still
        // gives correct per-stage differences.
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
    }
}

/// Milliseconds between two now_ns() readings.
pub fn ms(from: u64, to: u64) -> f64 {
    to.saturating_sub(from) as f64 / 1e6
}

static T0: OnceLock<u64> = OnceLock::new();
static TRACE: OnceLock<bool> = OnceLock::new();

/// Record the process start time. Call first thing in main.
pub fn start_clock() -> u64 {
    *T0.get_or_init(now_ns)
}

/// Milliseconds since start_clock().
pub fn since_start() -> f64 {
    ms(start_clock(), now_ns())
}

/// Print "trace <stage> <ms since start>" to stderr when MDED_TRACE is set.
pub fn trace(stage: &str) {
    if *TRACE.get_or_init(|| std::env::var_os("MDED_TRACE").is_some()) {
        eprintln!("trace {stage:<14} {:7.3} ms", since_start());
    }
}

/// Write a premultiplied RGBA8 buffer as a straight-alpha RGBA PNG.
pub fn write_png(path: &Path, premul: &[u8], w: u32, h: u32) -> Result<(), String> {
    let mut px = premul.to_vec();
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    let f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&px).map_err(|e| e.to_string())?;
    wr.finish().map_err(|e| e.to_string())
}

/// Open a URL or file with the desktop's default handler, detached. The child is reaped
/// on a short-lived thread so it never lingers as a zombie.
pub fn open_url(url: &str) {
    use std::process::{Command, Stdio};
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = Command::new("xdg-open");
    cmd.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("mded: cannot open {url}: {e}"),
    }
}

/// Resolve a link target from the document: URLs and mailto stay as they are, relative
/// paths are taken relative to the markdown file's directory. None for in-page anchors.
pub fn resolve_link(link: &str, file: Option<&Path>) -> Option<String> {
    if link.is_empty() || link.starts_with('#') {
        return None;
    }
    if link.contains("://") || link.starts_with("mailto:") {
        return Some(link.to_string());
    }
    let p = Path::new(link);
    if p.is_absolute() {
        return Some(link.to_string());
    }
    let dir = file.and_then(Path::parent).filter(|d| !d.as_os_str().is_empty());
    Some(match dir {
        Some(d) => d.join(p).to_string_lossy().into_owned(),
        None => link.to_string(),
    })
}

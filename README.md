# Quire

**A markdown notes app and editor that opens before you finish clicking.**

- **~10 ms** from launch to first frame on Linux, even for a 4.4 MB file (the whole King James Bible).
- **~18 MB** of memory with a note open. One 10 MB binary, no Electron, no web view, no GTK or Qt, no GPU required.
- Notes library with folders, tags, pins and daily notes; tabs; outline; rendered view with a full source editor (optional vim keys); 15 colour schemes.
- Native on **Linux (Wayland)**, **Windows** and **macOS (Intel and Apple Silicon)**. Early alpha.

> Status: **0.1 "Folio", early alpha.** It works and it is fast, but expect rough edges and
> breaking changes. Back up your notes.

---

## Screenshots

Coming soon.

## Why it is fast

Quire draws its whole interface itself, in software, into a plain pixel buffer that the
OS shows. There is no toolkit to start, no browser engine to boot and no GPU context to
create. Concretely:

- **It does almost nothing before the first frame.** The file is read with `mmap`, only the
  first screenful of markdown is parsed, fonts come from a small path cache instead of a
  fontconfig query, and everything else (the rest of the document, the notes library,
  fallback fonts, spellcheck) loads after the window is already showing.
- **It links almost nothing.** The Linux binary links `libc`, `libm`, `libgcc_s` and
  `libxkbcommon`, and talks Wayland directly. On Windows it is plain Win32 and GDI, with
  only system DLLs. On macOS it uses AppKit and Core Animation only for the window; text
  is shaped and drawn by Quire itself.
- **Large files stay cheap.** Layout is lazy: only visible blocks are laid out, heights of
  the rest are estimated and corrected as you scroll, so a 31,000-verse document opens as
  fast as a shopping list.

### Numbers

Measured from just before `exec` to the first frame, median of repeated runs
(`python3 tools/bench.py`):

| File | First frame committed | On screen (after the compositor) |
|---|---|---|
| `sample.md` (1 KB) | **9.8 ms** | 17 ms |
| King James Bible (4.4 MB) | **10.4 ms** | 21 ms |

Linux, Wayland, a mid-range laptop from a few years ago.

| | |
|---|---|
| Memory (RSS), small note | ~18 MB |
| Memory (RSS), whole Bible open | ~34 MB |
| Linux binary (stripped) | 10 MB, most of it syntax-highlighting definitions |
| macOS download | 3.4 MB zipped |

On macOS (an older Intel Mac) the first frame is on screen about 120 ms after
the process starts. About 100 ms of that is AppKit starting up and creating the window,
which every Mac app pays; Quire draws its first frame on a second thread in the meantime, so
it is ready the moment the window exists.

### Is it the fastest markdown editor in the world?

We looked. The fastest launch claims we could find from other markdown editors are
"under 100 ms" ([NoAIMD](https://noaimd.vercel.app/fix-obsidian-slow-lag-2026),
[Feather MD](https://prathamreet.github.io/featherMD/)). General-purpose native editors
known for speed land in the hundreds of milliseconds in published tests (one test put
[Zed at 338 ms and Sublime Text 4 at 381 ms](https://sdtimes.com/softwaredev/sd-times-open-source-project-of-the-week-zed/)),
and Electron-based note apps take seconds.

Quire's first frame on Linux is around **10 ms**, about ten times under the best claim we
found. We have not benchmarked the others on the same machine, so treat this as a strong
claim rather than proof. **If you know a GUI markdown editor that opens faster, open an
issue** and we will measure it.

---

## Features

**Notes library**
- Library column: Today (daily notes in `Daily/YYYY-MM-DD.md`), All notes, Recent, Pinned.
- Add any folders you want; browse them as a tree. `#tags` are collected from all notes.
- Note list with titles, first-line previews and dates.
- Spaces: separate sets of folders, pins and open tabs.
- Create, rename, move and trash files and folders from right-click menus.

**Reading and writing**
- Opens in a rendered view; switch to the source editor at the same spot with `Ctrl+E`
  (`⌘E`), `Esc` or a double-click.
- Real tables, inline images, syntax-highlighted code blocks, clickable task checkboxes,
  links.
- Source editor with markdown syntax colours, undo/redo, auto pairs, list continuation,
  optional vim mode and optional Hunspell spellcheck.
- Formatting toolbar, find and replace, go to heading, outline, command palette.
- Tabs, or one window per file if you prefer. Reopens your last file where you left off.
- Export to HTML.

**Look**
- 15 colour schemes: Dark, Light, Nord, Dracula, Gruvbox (dark and light), Solarized (dark
  and light), Catppuccin (Mocha and Latte), Tokyo Night, Rosé Pine, One Dark, Sepia. Or
  follow the system's light/dark setting.
- Adjustable text size, column width, line and paragraph spacing, margins and corner radius.
- Codicons-based icons, built into the binary.

**Platform**
- Linux: Wayland native (no X11), IME and compose keys via `text-input-v3` and
  xkbcommon, xdg-desktop-portal dark mode and optional file dialogs.
- macOS: native menu bar and right-click menus, Cmd shortcuts, IME and dead keys,
  dark mode, Retina.
- Windows: plain Win32, per-monitor DPI, IME, native right-click menus, dark title bar,
  Recycle Bin for deleted notes. No installer, no runtime to install.

## Install

Download from the [Releases](../../releases) page.

**Linux (x86_64, Wayland):**

```sh
tar xf quire-*-linux-x86_64.tar.gz
cd quire-*-linux-x86_64
./install.sh            # installs ~/.local/bin/quire and a desktop entry
```

Needs a Wayland compositor and `libxkbcommon`. The binary was built on a current
Linux system (glibc 2.44); on older distros build from source.

**Windows (x86_64):** download the Windows zip, unzip it and run `Quire.exe`. Nothing to
install. The exe is not signed yet, so SmartScreen may warn: choose **More info**, then
**Run anyway**. Settings live in `%APPDATA%\quire`.

**macOS:** download the Intel or Apple Silicon zip, unzip it and drag **Quire.app** to
Applications. The app is not notarized yet, so the first time right-click it and choose
**Open** (or run `xattr -dr com.apple.quarantine /Applications/Quire.app`). The Apple
Silicon build is cross-compiled and not yet tested on real hardware: reports welcome.

**From source** (Rust 1.85+):

```sh
cargo build --release          # binary: target/release/quire
tools/install.sh               # Linux: install for the current user
tools/build-mac.sh intel|arm   # macOS: build Quire.app and a zip in dist/
tools/build-windows.sh         # Windows: cross-build the zip from Linux (mingw-w64)
```

## Usage

```
quire [FILE.md]                       open a file (no argument: reopen the last one)
quire --theme dark|light FILE.md
quire --png OUT.png [--size WxH] [--scale S] FILE.md   headless render to PNG
quire --bench FILE.md                 print first-frame times and exit
```


Settings live in `~/.config/quire/config.toml` and in the settings screen (`Ctrl+,` /
`⌘,`); changes apply live. Set `MDED_TRACE=1` to print per-stage startup times.

### Keys

On macOS use `⌘` where this says `Ctrl`.

| Keys | Action |
|---|---|
| `Ctrl+E`, `Esc` | switch between rendered view and source editor |
| `Ctrl+S`, `Ctrl+Shift+S` | save, save as |
| `Ctrl+O`, `Ctrl+N`, `Ctrl+T`, `Ctrl+W` | open, new, new tab, close tab |
| `Ctrl+F`, `Ctrl+H`, `Ctrl+G` | find, replace, go to heading |
| `Ctrl+Shift+P` | command palette |
| `Ctrl+B`, `Ctrl+I`, `Ctrl+K` | bold, italic, link |
| `Ctrl+0` … `Ctrl+6` | paragraph, heading 1–6 |
| `Ctrl+Shift+B`, `F9` | sidebar, outline |
| `Ctrl+=`, `Ctrl+-`, `Ctrl+Shift+0` | zoom in, out, reset |
| `Ctrl+,` | settings |
| `F11` | fullscreen |

## Versions

Releases are named after book formats, each one smaller than the last, because Quire only
gets lighter:

| Version | Name |
|---|---|
| 0.1 | **Folio** (this one) |
| 0.2 | Quarto |
| 0.3 | Octavo |
| 0.4 | Duodecimo |
| 0.5 | Sextodecimo |
| 1.0 | Quire |

A *quire* is the folded stack of sheets a book is sewn from. Tags follow semver with a
pre-release suffix, e.g. `v0.1.0-alpha.1`.

## How it is built

Rust, about 22k lines. Markdown parsing with `pulldown-cmark`, text shaping with
`rustybuzz`, glyph rasterizing with `swash`, shapes with `tiny-skia`, syntax highlighting
with `syntect`, spellcheck with `spellbook`. Only `src/platform/` talks to the OS:
`wayland.rs` (smithay-client-toolkit) on Linux, `windows.rs` (raw Win32 via `windows-sys`,
frames blitted with GDI) on Windows and `macos.rs` (AppKit via `objc2`, frames handed to
Core Animation through IOSurfaces) on macOS. Everything else draws into an RGBA
buffer and is OS-independent.

## Licences

Quire is free software under the [GNU General Public License v3.0](LICENSE) (GPL-3.0-only).

Icons: a subset of [Codicons](https://github.com/microsoft/vscode-codicons) (CC BY 4.0) and
[Material Design Icons](https://github.com/Templarian/MaterialDesign) (Apache 2.0) via
[Nerd Fonts](https://github.com/ryanoasis/nerd-fonts) (MIT); see `assets/LICENSE-icons`.

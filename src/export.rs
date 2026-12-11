//! HTML export (Ctrl+Shift+E): pulldown-cmark's HTML renderer with the same extensions as
//! md.rs, wrapped in a standalone page with embedded CSS matching the current theme
//! (light or dark), images left as relative links. Writes FILE.html next to FILE.md
//! (atomic). PDF export is out of scope. Owned by the `shell` builder.

use crate::api::{Color, Theme};
use std::path::{Path, PathBuf};

fn css(c: Color) -> String {
    if c.a == 255 {
        format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
    } else {
        format!("rgba({},{},{},{:.3})", c.r, c.g, c.b, c.a as f32 / 255.0)
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Standalone HTML page for `src`.
pub fn to_html(src: &str, title: &str, theme: &Theme) -> String {
    use pulldown_cmark::{html, Options, Parser};
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut body = String::with_capacity(src.len() * 3 / 2);
    html::push_html(&mut body, Parser::new_ext(src, opts));
    let t = theme;
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<style>
body {{ background: {bg}; color: {fg}; font: 16px/1.6 system-ui, sans-serif; margin: 0; }}
main {{ max-width: 760px; margin: 0 auto; padding: 32px 24px 64px; }}
h1, h2, h3, h4, h5, h6 {{ color: {heading}; line-height: 1.25; margin: 1.4em 0 0.5em; }}
h1, h2 {{ border-bottom: 1px solid {rule}; padding-bottom: 0.25em; }}
a {{ color: {link}; }}
code, pre {{ font-family: ui-monospace, monospace; font-size: 0.92em; background: {code_bg}; border-radius: 4px; }}
code {{ padding: 0.1em 0.35em; }}
pre {{ padding: 12px 14px; overflow-x: auto; }}
pre code {{ padding: 0; background: none; }}
blockquote {{ margin: 1em 0; padding: 0 1em; border-left: 3px solid {quote}; color: {dim}; }}
hr {{ border: 0; border-top: 1px solid {rule}; margin: 2em 0; }}
table {{ border-collapse: collapse; margin: 1em 0; }}
th, td {{ border-bottom: 1px solid {rule}; padding: 6px 12px; text-align: left; }}
li > input[type=checkbox] {{ margin-right: 0.4em; }}
ul:has(> li > input[type=checkbox]) {{ list-style: none; padding-left: 1.2em; }}
img {{ max-width: 100%; }}
</style>
</head>
<body>
<main>
{body}</main>
</body>
</html>
"#,
        title = escape(title),
        bg = css(t.bg),
        fg = css(t.fg),
        heading = css(t.heading),
        rule = css(t.rule),
        link = css(t.link),
        code_bg = css(t.code_bg),
        quote = css(t.quote_bar),
        dim = css(t.dim),
    )
}

/// Export next to `md_path` (or ./untitled.html). Returns the written path.
pub fn export(md_path: Option<&Path>, src: &str, theme: &Theme) -> Result<PathBuf, String> {
    let out = match md_path {
        Some(p) => p.with_extension("html"),
        None => PathBuf::from("untitled.html"),
    };
    let title = md_path
        .and_then(|p| p.file_stem())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "untitled".into());
    let html = to_html(src, &title, theme);
    let tmp = out.with_extension("html.tmp");
    std::fs::write(&tmp, html).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &out).map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn page() {
        let h = super::to_html("# Hi\n\n- [x] done\n\n|a|b|\n|-|-|\n|1|2|\n", "t<", &crate::theme::dark());
        assert!(h.contains("<h1>Hi</h1>"));
        assert!(h.contains("checkbox"));
        assert!(h.contains("<table>"));
        assert!(h.contains("<title>t&lt;</title>"));
    }
}

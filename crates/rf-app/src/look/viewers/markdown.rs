//! Markdown, rendered (headings, lists, code, links, tables) instead of the raw text the text
//! viewer would show. Very large files: the first 2 MB.

use gpui::*;
use rf_ui::text::Markdown;
use super::document::DocView;

use crate::look::viewer::{Prepared, Probe, Viewer};
use crate::t;

const EXTENSIONS: &[&str] = &["md", "markdown", "mdx", "mdown", "mkd", "mkdn", "rmd", "qmd", "ipynb"];
const READ_MAX: usize = 2 << 20;

#[derive(Default)]
pub struct MarkdownViewer {
    view: Option<Entity<DocView>>,
}

pub(crate) fn parse(source: &str) -> Markdown {
    Markdown::parse(&rf_convert::heading_signs(&html_blocks_as_text(&github_alerts(source))), open_link, raised)
}

/// The text of a `<sup>` or `<sub>` in a line of Markdown: `10<sup>2</sup>` is 10², not 102.
pub(super) fn raised(tag: &str, text: &str) -> String {
    let (mut out, mut open) = (String::new(), None);
    rf_convert::level_tag(tag, false, &mut out, &mut open);
    out.push_str(text);
    rf_convert::level_tag(tag, true, &mut out, &mut open);
    out
}

/// Opens a link clicked in a previewed document (Markdown, a notebook, a web page, a Word file, an email). A web or mail link
/// opens at once; anything else (a program's path, a `file:` URL, a share on another computer, another program's own scheme)
/// is asked about first, with the whole target shown: the text of a link need not match where it goes, and opening it through
/// the shell would start a program, or send the user's sign-in to the share's host (reported privately).
pub(super) fn open_link(url: &str, window: &mut Window, cx: &mut App) {
    if is_web_link(url) {
        cx.open_url(url);
        return;
    }
    let target = url.to_string();
    crate::prompt::show(
        crate::t!("Bu bağlantı açılsın mı?"),
        Some(format!("{}\n\n{url}", crate::t!("Bu bağlantı bir web sayfası değil. Açılınca bir program başlayabilir ya da başka bir bilgisayardaki bir klasöre bağlanılabilir:"))),
        None,
        vec![
            crate::prompt::Button::new(crate::t!("Aç"), crate::prompt::Kind::Danger, move |_, _, cx| {
                cx.open_url(&target);
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

/// Whether a link only shows a web page or starts a mail: `http:`, `https:` or `mailto:`.
fn is_web_link(url: &str) -> bool {
    let url = url.trim_start();
    url.split_once(':').is_some_and(|(scheme, _)| ["http", "https", "mailto"].iter().any(|s| scheme.eq_ignore_ascii_case(s)))
}

fn read(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path)?.take(READ_MAX as u64).read_to_end(&mut buf)?;
    // UTF-8, UTF-16 or an old code page, as in the text viewer. The end of a long file can cut a letter in two, and that is no sign
    // of an old code page.
    if buf.len() == READ_MAX && let Err(e) = std::str::from_utf8(&buf) && e.error_len().is_none() {
        buf.truncate(e.valid_up_to());
    }
    Ok(rf_core::textload::detect_and_decode(&buf).0)
}

/// The sign and the length of the code fence `t` opens. A longer one can hold shorter ones, as a page about Markdown does.
fn starts_fence(t: &str) -> Option<(char, usize)> {
    let sign = t.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let n = t.chars().take_while(|c| *c == sign).count();
    // (```code``` in one line is no fence)
    (n >= 3 && !(sign == '`' && t[n..].contains('`'))).then_some((sign, n))
}

/// Whether `t` closes the fence: the same sign, at least as many of them, and nothing after.
fn ends_fence(t: &str, (sign, n): (char, usize)) -> bool {
    let rest = t.trim_start_matches(sign);
    t.len() - rest.len() >= n && rest.trim().is_empty()
}

/// GitHub's alerts (`> [!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]` on a quote's first line) as a quote under its
/// title in bold, the way GitHub shows them; the Markdown parser knows nothing of the marker and showed it as text in a plain quote
/// (Discord, 2026-12-09). The titles stay in English, as on GitHub. Fenced code blocks are left alone.
pub(crate) fn github_alerts(md: &str) -> String {
    const KINDS: [(&str, &str); 5] = [("NOTE", "Note"), ("TIP", "Tip"), ("IMPORTANT", "Important"), ("WARNING", "Warning"), ("CAUTION", "Caution")];
    let mut out = String::with_capacity(md.len() + 64);
    let mut fence: Option<(char, usize)> = None;
    for line in md.lines() {
        let t = line.trim_start();
        if let Some(f) = fence {
            if ends_fence(t, f) {
                fence = None;
            }
        } else if let Some(f) = starts_fence(t) {
            fence = Some(f);
        } else if let Some(rest) = t.strip_prefix('>')
            && let Some(inner) = rest.trim_start().strip_prefix("[!")
            && let Some((kind, after)) = inner.split_once(']')
            && let Some((_, title)) = KINDS.iter().find(|(k, _)| k.eq_ignore_ascii_case(kind))
        {
            let indent = &line[..line.len() - t.len()];
            let after = after.trim();
            out.push_str(indent);
            out.push_str("> **");
            out.push_str(title);
            out.push_str("**");
            if !after.is_empty() {
                out.push(' ');
                out.push_str(after);
            }
            // (a line of its own, so the text under the title starts a new line in the quote)
            out.push_str("
");
            out.push_str(indent);
            out.push_str(">
");
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The HTML blocks of a Markdown text (a README's `<p align="center">` with its links and badges) as plain Markdown (issue 955).
///
/// The preview renders Markdown, so convert centred README headers and badges before parsing.
/// Links stay links (`[text](url)`), `<b>` / `<i>` stay bold / italic, `<h1>`..`<h6>` stay headings,
/// a picture leaves its alt text, a `<pre>` is a code block and a `<br>` a line break, every other tag and every comment goes. Leave
/// inline HTML and fenced code blocks alone.
pub(crate) fn html_blocks_as_text(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let (mut fence, mut in_block, mut in_comment, mut prev_blank) = (None::<(char, usize)>, false, false, true);
    let mut lists = HtmlLists::default();
    for line in md.lines() {
        let t = line.trim_start();
        let lead = line.len() - t.len();
        if lists.code.is_some() {
            lists.push_html(line, &mut in_comment, &mut out);
            prev_blank = false;
            continue;
        }
        if let Some(f) = fence {
            if ends_fence(t, f) {
                fence = None;
            }
        } else if !in_block && !in_comment && lead < 4 && let Some(f) = starts_fence(t) {
            fence = Some(f);
        } else if t.is_empty() && !in_comment {
            in_block = false;
        } else if in_block || in_comment || (lead < 4 && starts_html_block(t, prev_blank)) {
            in_block = true;
            lists.push_html(line, &mut in_comment, &mut out);
            prev_blank = false;
            continue;
        }
        if !t.is_empty() {
            lists.leave_items();
        }
        prev_blank = t.is_empty();
        out.push_str(line);
        out.push('\n');
    }
    lists.end_code(&mut out);
    if !md.ends_with('\n') {
        out.pop();
    }
    out
}

/// A whole HTML page as Markdown text, for DirectLook's document view.
///
/// WHY (issue 802: DirectLook closed on a saved web page, its crash.log `inline_flow.rs:498:32: index out of bounds`). It is the
/// panic of issue 955: the toolkit's HTML parser gives every paragraph the same element id. 955's way round it covered Markdown
/// only, and an .html file still went to that parser whole. Here the page goes the same way as a README's HTML blocks: every
/// block-level tag starts a line of its own, each line loses its tags (links, bold, italic and headings stay, pictures leave their
/// alt text), and the result is drawn as Markdown. Tables and layout are lost; the text and its links are kept, and nothing can
/// close the app.
pub(crate) fn html_page_as_text(html: &str) -> String {
    // a line break before each block-level tag, so that a heading or a paragraph is a line of its own
    const BREAK_BEFORE: &[&str] = &[
        "p", "div", "h1", "h2", "h3", "h4", "h5", "h6", "tr", "br", "table", "blockquote", "section", "article", "pre", "hr", "header", "footer", "nav", "main", "aside", "figure", "figcaption", "dt", "dd", "details", "summary",
    ];
    // (a list's lines follow each other)
    const LINE_BEFORE: &[&str] = &["li", "ul", "ol"];
    let mut spaced = String::with_capacity(html.len() + html.len() / 16);
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        spaced.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let after = after.strip_prefix('/').unwrap_or(after);
        let name: String = after.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        if BREAK_BEFORE.contains(&name.as_str()) {
            spaced.push_str("\n\n");
        } else if LINE_BEFORE.contains(&name.as_str()) {
            spaced.push('\n');
        }
        spaced.push('<');
        rest = &rest[i + 1..];
        // (a tag can go over several lines, one for each attribute; the lines are read one by one below)
        if !name.is_empty() && let Some(end) = rest.find('>') {
            spaced.extend(rest[..end].chars().map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c }));
            // (code keeps its own lines)
            if name == "pre" && !rest.starts_with('/') {
                let code = find_tag(&rest[end..], "</pre").unwrap_or(rest.len() - end);
                spaced.push_str(&rest[end..end + code]);
                rest = &rest[end + code..];
            } else {
                rest = &rest[end..];
            }
        }
    }
    spaced.push_str(rest);
    let mut out = String::with_capacity(spaced.len());
    let mut in_comment = false;
    let mut lists = HtmlLists::default();
    let mut blank = false;
    for mut line in spaced.lines() {
        if lists.code.is_some() || next_code(line, in_comment) == Some(0) {
            lists.gap |= blank && !out.is_empty() && !lists.at_item();
            blank = false;
            let Some(after) = lists.push_code(line, &mut out) else { continue };
            line = after;
        }
        let text = lists.strip(line, &mut in_comment);
        if text.trim().is_empty() {
            blank = true;
            continue;
        }
        if blank && !out.is_empty() && !lists.at_item() {
            lists.gap = true;
        }
        blank = false;
        lists.push_line(&text, &mut out);
    }
    lists.end_code(&mut out);
    if blank && !out.is_empty() {
        out.push('\n');
    }
    out
}

/// The HTML lists a line stands in, so that their items get the bullets and numbers of Markdown.
#[derive(Default)]
struct HtmlLists {
    /// From the outermost in: the number of the next item (`None` in a `<ul>`), and how far the text of the open item is indented.
    open: Vec<(Option<u32>, usize)>,
    /// The bullet or number of an item whose text has not come yet.
    marker: Option<String>,
    /// A blank line has to come before the next line: it starts a list, or a paragraph.
    gap: bool,
    /// A list has just ended: a blank line has to come before the next line, unless that is an item too.
    ended: bool,
    /// The HTML of an open `<pre>` so far.
    code: Option<String>,
    /// The last line is text of the HTML's, which a `<br>` can come after.
    after_text: bool,
}

impl HtmlLists {
    /// Lists deeper than this are shown at this depth: a broken page can open thousands of them.
    const DEEPEST: usize = 16;

    /// [`strip_tags`] for a line that has a list's tag at its start at most (see [`list_parts`]).
    fn strip(&mut self, line: &str, in_comment: &mut bool) -> String {
        if !*in_comment && let Some((name, closing, tag)) = list_tag(line.trim_start()) {
            match (name, closing) {
                ("li", false) => {
                    let marker = match self.open.last_mut() {
                        Some((next, indent)) => {
                            *indent = 0;
                            let n = attr(tag, "value").and_then(|v| v.parse().ok()).or(*next);
                            if next.is_some() {
                                *next = n.map(|n: u32| n.saturating_add(1));
                            }
                            next.and(n)
                        }
                        None => None,
                    };
                    self.marker = Some(marker.map_or("- ".to_string(), |n| format!("{n}. ")));
                }
                (_, false) => {
                    let first = (name == "ol").then(|| attr(tag, "start").and_then(|v| v.parse().ok()).unwrap_or(1));
                    // (in Markdown, only a list that starts at 1 may follow a line of text)
                    self.gap |= self.open.is_empty() || first.is_some_and(|n| n != 1);
                    self.open.push((first, 0));
                }
                ("li", true) => {}
                (_, true) => {
                    self.marker = None;
                    self.ended |= self.open.pop().is_some();
                }
            }
        }
        strip_tags(line, in_comment)
    }

    /// Whether the next line starts an item.
    fn at_item(&self) -> bool {
        self.marker.is_some()
    }

    /// The Markdown between the HTML ended the items: an item that comes now is indented no more.
    fn leave_items(&mut self) {
        self.open.iter_mut().for_each(|(_, indent)| *indent = 0);
        (self.marker, self.gap, self.ended, self.after_text) = (None, false, false, false);
    }

    /// Adds a line of a Markdown text's HTML.
    fn push_html(&mut self, mut line: &str, in_comment: &mut bool, out: &mut String) {
        loop {
            let code = if self.code.is_some() { Some(0) } else { next_code(line, *in_comment) };
            if code != Some(0) {
                let (text, rest) = line.split_at(code.unwrap_or(line.len()));
                for part in list_parts(text) {
                    let text = self.strip(part, in_comment);
                    self.push_line(&text, out);
                }
                line = rest;
            }
            if code.is_none() {
                break;
            }
            let Some(after) = self.push_code(line, out) else { break };
            line = after;
        }
    }

    /// Takes a line of a `<pre>`, or one that starts with it. What comes after its end is given back.
    fn push_code<'a>(&mut self, line: &'a str, out: &mut String) -> Option<&'a str> {
        let line = if self.code.is_none() { line.split_once('>').map_or("", |(_, rest)| rest) } else { line };
        let code = self.code.get_or_insert_default();
        let Some(end) = find_tag(line, "</pre") else {
            code.push_str(line);
            code.push('\n');
            return None;
        };
        code.push_str(&line[..end]);
        self.end_code(out);
        Some(line[end..].split_once('>').map_or("", |(_, rest)| rest))
    }

    /// Adds an open `<pre>` as a code block.
    fn end_code(&mut self, out: &mut String) {
        let Some(html) = self.code.take() else { return };
        let code = code_text(&html);
        if code.trim().is_empty() {
            return;
        }
        // (a fence longer than any in the code)
        let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        self.after_text = false;
        self.push_line(&fence, out);
        let indent = " ".repeat(self.indent());
        for line in code.trim_end().lines().skip_while(|l| l.trim().is_empty()).chain([fence.as_str()]) {
            if !line.is_empty() {
                out.push_str(&indent);
                out.push_str(line);
            }
            out.push('\n');
        }
        self.after_text = false;
    }

    /// How far the text of the open items is indented.
    fn indent(&self) -> usize {
        self.open.iter().take(Self::DEEPEST).map(|(_, indent)| indent).sum()
    }

    /// Adds a line of text, as an item or within one where it is in a list. (The indentation it has in the HTML goes: Markdown would
    /// read it as a code block.)
    fn push_line(&mut self, text: &str, out: &mut String) {
        let mut text = text.trim();
        // (a line break belongs to the line before: a line that begins with it would be HTML again)
        while let Some(rest) = text.strip_prefix(BREAK) {
            if self.after_text && !self.gap && !self.ended && self.marker.is_none() && out.ends_with('\n') && !out.ends_with("\n\n") {
                out.insert_str(out.len() - 1, BREAK);
            }
            text = rest.trim_start();
        }
        if text.is_empty() {
            return;
        }
        // (the view shows a line end as a space, which would stand before the text after a line break)
        if self.after_text && !self.gap && !self.ended && self.marker.is_none() && out.ends_with("<br>\n") {
            out.pop();
            out.push_str(text);
            out.push('\n');
            return;
        }
        self.after_text = true;
        if (self.gap || self.ended && self.marker.is_none()) && !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        (self.gap, self.ended) = (false, false);
        out.extend(std::iter::repeat_n(' ', self.indent()));
        if let Some(marker) = self.marker.take() {
            out.push_str(&marker);
            if let Some((_, indent)) = self.open.last_mut() {
                *indent = marker.len();
            }
        }
        out.push_str(text);
        out.push('\n');
    }
}

/// A line break, as the view reads it in a line of Markdown.
const BREAK: &str = "<br>";

/// Whether `s` starts with the tag `tag` ("</pre"), in capitals or not.
fn starts_tag(s: &str, tag: &str) -> bool {
    s.get(..tag.len()).is_some_and(|t| t.eq_ignore_ascii_case(tag)) && !s[tag.len()..].starts_with(|c: char| c.is_ascii_alphanumeric())
}

/// Where the first tag `tag` is in `s`.
fn find_tag(s: &str, tag: &str) -> Option<usize> {
    s.match_indices('<').map(|(i, _)| i).find(|&i| starts_tag(&s[i..], tag))
}

/// Where the first `<pre>` of a line of HTML is that is in no comment.
fn next_code(line: &str, in_comment: bool) -> Option<usize> {
    let mut at = if in_comment { line.find("-->")? + 3 } else { 0 };
    loop {
        at += line[at..].find('<')?;
        let rest = &line[at..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            at += 4 + comment.find("-->")? + 3;
        } else if starts_tag(rest, "<pre") {
            return rest.contains('>').then_some(at);
        } else {
            at += 1;
        }
    }
}

/// The text in the HTML of a `<pre>`: its lines stay, and its tags (the colours of the code) go.
fn code_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    // (a broken page can have thousands of starts and no end: that is looked for once)
    let (mut ends, mut comments_end) = (true, true);
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = if rest.starts_with("<!--") {
            let end = comments_end.then(|| rest[4..].find("-->")).flatten().map(|e| e + 7);
            comments_end = end.is_some();
            end
        } else if rest[1..].strip_prefix('/').unwrap_or(&rest[1..]).starts_with(|c: char| c.is_ascii_alphabetic()) {
            let end = ends.then(|| rest.find('>')).flatten().map(|e| e + 1);
            ends = end.is_some();
            end
        } else {
            None
        };
        match end {
            Some(_) if starts_tag(rest, "<br") => out.push('\n'),
            Some(_) => {}
            // a lone "<" is text
            None => out.push('<'),
        }
        rest = &rest[end.unwrap_or(1)..];
    }
    out.push_str(rest);
    rf_convert::decode_entities(&out)
}

/// The tag of a list or an item that `t` starts with: its name, whether it closes, and its text.
fn list_tag(t: &str) -> Option<(&'static str, bool, &str)> {
    let (tag, _) = t.strip_prefix('<')?.split_once(['<', '>']).filter(|(tag, _)| t[tag.len() + 1..].starts_with('>'))?;
    let name = tag.strip_prefix('/').unwrap_or(tag);
    let name = name.split(|c: char| !c.is_ascii_alphanumeric()).next()?;
    ["ul", "ol", "li"].into_iter().find(|n| n.eq_ignore_ascii_case(name)).map(|n| (n, tag.starts_with('/'), tag))
}

/// A line of HTML cut before each tag of a list or an item.
fn list_parts(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut from = 0;
    for (i, _) in line.match_indices('<') {
        if i > from && list_tag(&line[i..]).is_some() {
            parts.push(&line[from..i]);
            from = i;
        }
    }
    parts.push(&line[from..]);
    parts
}

/// Whether a line opens an HTML block: a comment, or a tag at the start of a line. A tag of the block kind (`<p>`, `<div>`, a
/// heading, a table…) opens one even right under a paragraph's line; any other (`<a>`, `<img>`, `<b>`) only after a blank line, as
/// CommonMark has it.
fn starts_html_block(t: &str, prev_blank: bool) -> bool {
    if t.starts_with("<!--") {
        return true;
    }
    let Some(rest) = t.strip_prefix('<') else { return false };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    if name.is_empty() || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return false;
    }
    const BLOCK: &[&str] = &[
        "p", "div", "h1", "h2", "h3", "h4", "h5", "h6", "table", "thead", "tbody", "tr", "td", "th", "ul", "ol", "li", "details", "summary",
        "center", "blockquote", "section", "header", "footer", "nav", "hr", "pre", "dl", "dt", "dd", "figure", "figcaption",
    ];
    BLOCK.contains(&name.as_str()) || prev_blank
}

/// A line of an HTML block as Markdown text (see [`html_blocks_as_text`]). `in_comment`: a `<!--` not yet closed, carried from line
/// to line.
fn strip_tags(line: &str, in_comment: &mut bool) -> String {
    let mut out = String::new();
    let mut link: Option<(usize, String)> = None;
    let mut raised = None;
    let mut s = line;
    loop {
        if *in_comment {
            match s.find("-->") {
                Some(i) => {
                    *in_comment = false;
                    s = &s[i + 3..];
                }
                None => break,
            }
        }
        let Some(i) = s.find('<') else {
            out.push_str(s);
            break;
        };
        out.push_str(&s[..i]);
        s = &s[i..];
        if s.starts_with("<!--") {
            *in_comment = true;
            s = &s[4..];
            continue;
        }
        let Some(end) = s.find('>') else {
            // a lone "<" is text
            out.push_str(s);
            break;
        };
        let tag = &s[1..end];
        s = &s[end + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        match (name.as_str(), closing) {
            ("a", false) => link = attr(tag, "href").map(|h| (out.len(), h)),
            ("a", true) => {
                // (a link whose start is gone, a heading's marker having replaced it, stays plain text)
                if let Some((at, href)) = link.take()
                    && let Some(text) = out.get(at..).map(|t| t.trim().to_string())
                {
                    out.truncate(at);
                    if !text.is_empty() {
                        out.push_str(&format!("[{text}]({href})"));
                    }
                }
            }
            ("b" | "strong", _) => out.push_str("**"),
            ("i" | "em", _) => out.push('*'),
            ("img", _) => out.push_str(&attr(tag, "alt").unwrap_or_default()),
            ("br", _) => out.push_str(BREAK),
            // (`10<sup>2</sup>` is 10², and no space stands before the 2)
            ("sup" | "sub", _) => rf_convert::level_tag(&name, closing, &mut out, &mut raised),
            (h, false) if h.len() == 2 && h.starts_with('h') && h.as_bytes()[1].is_ascii_digit() && out.trim().is_empty() => {
                out.clear();
                // (a link opened before the heading began has lost its start: its text stays plain)
                link = None;
                out.push_str(&"#".repeat(usize::from(h.as_bytes()[1] - b'0')));
                out.push(' ');
            }
            _ => out.push(' '),
        }
    }
    // (spaces left by dropped tags: one is enough)
    let mut tidy = String::with_capacity(out.len());
    for c in out.chars() {
        if !(c == ' ' && (tidy.ends_with(' ') || tidy.ends_with(BREAK))) {
            tidy.push(c);
        }
    }
    tidy
}

/// The value of attribute `name` in a tag's text (`a href="x"`), quoted with `"` or `'`.
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name).map(|i| i + from) {
        let before_ok = i == 0 || lower.as_bytes()[i - 1].is_ascii_whitespace();
        let rest = tag[i + name.len()..].trim_start();
        if before_ok && let Some(rest) = rest.strip_prefix('=') {
            let rest = rest.trim_start();
            let q = rest.chars().next()?;
            if q == '"' || q == '\'' {
                return rest[1..].find(q).map(|e| rest[1..1 + e].to_string());
            }
            return Some(rest.split_whitespace().next().unwrap_or("").to_string());
        }
        from = i + name.len();
    }
    None
}

/// `text` without the codes that colour it in a terminal (`ESC [ 1 ; 31 m`).
fn without_colours(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("\u{1b}[") {
        out.push_str(&rest[..i]);
        // (the numbers, then one letter that ends the code)
        rest = rest[i + 2..].trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, ';' | '?'));
        rest = rest.strip_prefix(|c: char| c.is_ascii_alphabetic()).unwrap_or(rest);
    }
    out.push_str(rest);
    out
}

/// A Jupyter notebook as Markdown: Markdown cells as they are, code cells fenced in the
/// notebook's language, their text outputs fenced after them. Pictures are left out.
fn notebook(bytes: &[u8]) -> Result<String, String> {
    let nb: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| t!("Jupyter defteri okunamadı").to_string())?;
    // `source` / `text` are a string or a list of lines
    let text = |v: &serde_json::Value| match v {
        serde_json::Value::Array(a) => a.iter().filter_map(|l| l.as_str()).collect::<String>(),
        v => v.as_str().unwrap_or_default().to_string(),
    };
    let fence = |out: &mut String, lang: &str, body: &str| {
        // a fence longer than any backtick run inside
        let ticks = "`".repeat(body.split(|c| c != '`').map(str::len).max().unwrap_or(0).max(2) + 1);
        out.push_str(&format!("{ticks}{lang}\n{}\n{ticks}\n\n", body.trim_end_matches('\n')));
    };
    let meta = &nb["metadata"];
    let lang = meta["kernelspec"]["language"].as_str().or(meta["language_info"]["name"].as_str()).unwrap_or("");
    let Some(cells) = nb["cells"].as_array() else { return Err(t!("Jupyter defteri okunamadı").to_string()) };
    let mut out = String::new();
    for cell in cells {
        let src = text(&cell["source"]);
        match cell["cell_type"].as_str() {
            Some("markdown") => out.push_str(&format!("{}\n\n", src.trim_end())),
            Some("code") => {
                fence(&mut out, lang, &src);
                for o in cell["outputs"].as_array().into_iter().flatten() {
                    let t = match o["output_type"].as_str() {
                        Some("stream") => text(&o["text"]),
                        // a cell that failed: Python's own report, or the name of the error and what it says
                        Some("error") => {
                            let lines: Vec<&str> = o["traceback"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).collect();
                            if lines.is_empty() { format!("{}: {}", text(&o["ename"]), text(&o["evalue"])) } else { lines.join("\n") }
                        }
                        _ => text(&o["data"]["text/plain"]),
                    };
                    let t = without_colours(&t);
                    if !t.trim().is_empty() {
                        fence(&mut out, "", &t);
                    }
                }
            }
            _ => fence(&mut out, "", &src),
        }
    }
    Ok(out)
}

impl Viewer for MarkdownViewer {
    fn name(&self) -> &'static str {
        "markdown"
    }
    fn priority(&self) -> i32 {
        // ahead of the plain text viewer
        -4
    }
    fn can_handle(&self, f: &Probe) -> bool {
        f.is_file() && EXTENSIONS.contains(&f.ext.as_str())
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        let path = f.path.clone();
        let is_notebook = f.ext == "ipynb";
        self.view = Some(DocView::load(cx, move || {
            let source = if is_notebook {
                notebook(&std::fs::read(&path).map_err(|e| e.to_string())?)?
            } else {
                read(&path).map_err(|e| e.to_string())?
            };
            Ok(parse(&source))
        }));
        Prepared::new((900.0, 760.0), super::file_name(&f.path))
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        match &self.view {
            Some(v) => v.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}

#[cfg(test)]
mod tests {
    use super::html_blocks_as_text as tame;

    #[test]
    fn only_web_and_mail_links_open_without_asking() {
        for url in ["https://rustyfiles.com", "HTTP://x.y/a", "mailto:a@b.c", " https://x"] {
            assert!(super::is_web_link(url), "{url}");
        }
        for url in ["C:\\Windows\\System32\\notepad.exe", "file:///C:/x.exe", "\\\\host\\share\\a", "ms-settings:", "steam://run/1", "javascript:x", "relative/readme.md", ""] {
            assert!(!super::is_web_link(url), "{url}");
        }
    }

    #[test]
    fn github_alerts_become_a_titled_quote() {
        let md = "> [!NOTE]
> Useful.

> [!warning] Mind this
> More.

```
> [!TIP]
```
> plain quote
";
        assert_eq!(
            super::github_alerts(md),
            "> **Note**
>
> Useful.

> **Warning** Mind this
>
> More.

```
> [!TIP]
```
> plain quote
"
        );
        assert_eq!(super::github_alerts("> [!UNKNOWN]
"), "> [!UNKNOWN]
", "only GitHub's five kinds");
    }

    #[test]
    fn a_notebook_shows_the_errors_of_its_cells_without_colour_codes() {
        let nb = r#"{"metadata":{},"cells":[{"cell_type":"code","source":"1/0","outputs":[
            {"output_type":"stream","text":["\u001b[32mok\u001b[0m\n"]},
            {"output_type":"error","ename":"ZeroDivisionError","evalue":"division by zero","traceback":["\u001b[1;31m----\u001b[0m","\u001b[1;31mZeroDivisionError\u001b[0m: division by zero"]},
            {"output_type":"error","ename":"E","evalue":"why","traceback":[]}]}]}"#;
        assert_eq!(super::notebook(nb.as_bytes()).unwrap(), "```\n1/0\n```\n\n```\nok\n```\n\n```\n----\nZeroDivisionError: division by zero\n```\n\n```\nE: why\n```\n\n");
        assert_eq!(super::without_colours("a\u{1b}[0;1mb\u{1b}[Kc\u{1b}"), "abc\u{1b}");
    }

    #[test]
    fn a_notebook_becomes_markdown() {
        let nb = r##"{"metadata":{"kernelspec":{"language":"python"}},"nbformat":4,"cells":[
            {"cell_type":"markdown","source":["# Analiz\n","giriş"]},
            {"cell_type":"code","source":"print(1)","outputs":[{"output_type":"stream","text":["1\n"]},{"output_type":"display_data","data":{"image/png":"AAAA"}}]},
            {"cell_type":"code","source":"x = '```'","outputs":[{"output_type":"execute_result","data":{"text/plain":"'```'"}}]}]}"##;
        assert_eq!(
            super::notebook(nb.as_bytes()).unwrap(),
            "# Analiz\ngiriş\n\n```python\nprint(1)\n```\n\n```\n1\n```\n\n````python\nx = '```'\n````\n\n````\n'```'\n````\n\n"
        );
        assert!(super::notebook(b"{}").is_err() && super::notebook(b"not json").is_err());
    }

    /// Issue 802: a saved web page reaches DirectLook as Markdown with no tag left; headings, links and paragraphs stay.
    #[test]
    fn a_web_page_becomes_markdown_with_no_tag_left() {
        let html = "<html><body>\n<!-- saved by SingleFile -->\n<div class=\"x\"><h2>Title</h2><p>First <b>bold</b> line,\n    with an <a href=\"https://e.com/a\">anchor</a>.</p><p>Second</p>\n<ul><li>one</li><li>two</li></ul>\n<img alt=\"Chart\" src=\"data:image/png;base64,AAAA\"></div></body></html>";
        let got = super::html_page_as_text(html);
        assert!(got.contains("## Title"), "{got}");
        assert!(got.contains("**bold**"), "{got}");
        assert!(got.contains("[anchor](https://e.com/a)"), "{got}");
        assert!(got.contains("Second") && got.contains("one") && got.contains("two") && got.contains("Chart"), "{got}");
        assert!(!got.contains('<') && !got.contains("SingleFile"), "no tag and no comment is left: {got}");
        assert!(!got.lines().any(|l| l.starts_with("    ")), "no line reads as a code block: {got}");
        // tags over several lines
        let long = "<div\n  class=\"a\"\r\n  id=\"b\"\n>One <a\n   class=\"c\"\n   href=\"https://e.com/b\">link</a> and 1 < 2</div>\n<img\n  src=\"x.png\"\n  alt=\"Cat\">";
        assert_eq!(super::html_page_as_text(long), "One [link](https://e.com/b) and 1 < 2\n\nCat\n");
        // raised and lowered text
        let signs = "<p>10<sup>-3</sup> mol of H<sub>2</sub>O on the 1<sup>st</sup>, see <b>m<sup>2</sup></b><sup><a href=\"#1\">[1]</a></sup></p>";
        assert_eq!(super::html_page_as_text(signs), "10⁻³ mol of H₂O on the 1st, see **m²**[[1]](#1)\n\n");
    }

    #[test]
    fn raised_and_lowered_text_in_a_line() {
        assert_eq!(super::raised("sup", "-3"), "⁻³");
        assert_eq!(super::raised("sub", "2"), "₂");
        assert_eq!(super::raised("sup", "st"), "st");
    }

    /// Issue 955: a README's centred header (several HTML blocks) closed the app; it reaches the view as Markdown.
    #[test]
    fn html_blocks_become_markdown_and_the_rest_stays_as_it_is() {
        let md = "<p align=\"center\">\n  <a href=\"README.md\">English</a> ·\n  <b>Русский</b> ·\n</p>\n\n<h1 align=\"center\">rustyfiles</h1>\n\n<img alt=\"Cover\" src=\"c.png\" width=\"100%\">\n\n# Title\n\nText with <sub>inline</sub> HTML.\n";
        let got = tame(md);
        assert_eq!(got, "[English](README.md) ·\n**Русский** ·\n\n# rustyfiles\n\nCover\n\n# Title\n\nText with <sub>inline</sub> HTML.\n");
        assert!(!got.lines().any(|l| l.trim_start().starts_with('<')), "no HTML block is left");
    }

    #[test]
    fn code_blocks_comments_and_plain_text_are_kept() {
        let md = "```html\n<p>kept</p>\n```\n\n<!-- a\nnote -->\nAfter\n\n    <div>indented: code</div>\n\na < b and c > d";
        assert_eq!(tame(md), "```html\n<p>kept</p>\n```\n\nAfter\n\n    <div>indented: code</div>\n\na < b and c > d");
    }

    #[test]
    fn a_long_fence_holds_shorter_ones() {
        let md = "````md\n```html\n<p>kept</p>\n```\n<p>kept too</p>\n> [!NOTE]\n````\n\n<p>text</p>\n\n~~~\n```\n<p>kept</p>\n~~~~\n";
        assert_eq!(tame(md), "````md\n```html\n<p>kept</p>\n```\n<p>kept too</p>\n> [!NOTE]\n````\n\ntext\n\n~~~\n```\n<p>kept</p>\n~~~~\n");
        assert_eq!(super::github_alerts(md), md);
        // a line that only begins like the end does not end it, and code in one line begins none
        assert_eq!(tame("```\n```js\n<p>kept</p>\n```\n"), "```\n```js\n<p>kept</p>\n```\n");
        assert_eq!(tame("```a```\n\n<p>text</p>\n"), "```a```\n\ntext\n");
    }

    #[test]
    fn html_lists_keep_their_bullets_and_numbers() {
        assert_eq!(tame("Features:\n<ul>\n  <li>One</li>\n  <li><b>Two</b>\n    words</li>\n</ul>\nAfter\n"), "Features:\n\n- One\n- **Two**\n  words\n\nAfter\n");
        assert_eq!(tame("<ol><li>a</li><li>b</li></ol>\n\nAfter"), "1. a\n2. b\n\nAfter");
        assert_eq!(tame("<ol start=\"9\">\n<li>a\n<ul><li>x</li><li>y</li></ul></li>\n<li>b\n<ul><li>z</li></ul></li></ol>"), "9. a\n   - x\n   - y\n10. b\n    - z");
        assert_eq!(tame("<!-- <ul><li>no</li></ul> -->\n<p>text</p>\n"), "text\n");
        // Markdown between the HTML stays as it is
        assert_eq!(tame("<ul>\n<li>\n\n**a**\n\n</li>\n</ul>\n\nAfter\n"), "\n**a**\n\n\nAfter\n");
        let page = "<p>Before</p>\n<ul>\n  <li><p>One</p>\n  <p>more</p></li>\n  <li>Two\n    <ol><li>x</li>\n <li>y</li></ol>\n  </li>\n</ul>\n<p>After</p>";
        // a broken page that opens list after list
        assert!(super::html_page_as_text(&"<ul><li>a".repeat(1000)).lines().all(|l| l.trim_start() == "- a" && l.len() < 40));
        assert_eq!(super::html_page_as_text(page), "Before\n\n- One\n\n  more\n- Two\n  1. x\n  2. y\n\nAfter\n\n");
    }

    #[test]
    fn preformatted_html_is_a_code_block() {
        assert_eq!(tame("Run:\n<pre>\nnpm i\n\n  npm start\n</pre>\nAfter\n"), "Run:\n```\nnpm i\n\n  npm start\n```\nAfter\n");
        assert_eq!(tame("<div><PRE lang=\"c\"><code>if (a &lt; b &amp;&amp; <b>c</b>)<br/>  x &lt;&lt;= 1;</code></PRE> end</div>"), "```\nif (a < b && c)\n  x <<= 1;\n```\nend");
        // Markdown in it is code too, and a longer fence holds the ones it has
        assert_eq!(tame("<pre>\n```\n# no\n\n<!-- x --><ul><li>- no</li>\n```\n</pre>\n\n# Yes\n"), "````\n```\n# no\n\n- no\n```\n````\n\n# Yes\n");
        assert_eq!(tame("<ol>\n<li>Get it\n<pre>a\n b</pre></li>\n<li><pre>c</pre></li>\n</ol>\n"), "1. Get it\n   ```\n   a\n    b\n   ```\n2. ```\n   c\n   ```\n");
        assert_eq!(tame("<p>\n<!-- <pre> -->\na</p>\n\n<pre></pre>\n<prefix>b\n"), "a\n\nb\n");
        assert_eq!(tame("<pre>open\n\nend"), "```\nopen\n\nend\n```");
        let page = "<p>See</p><pre class=\"x\"\n id=\"y\"><span\n class=\"k\">fn</span> a() {\r\n\tb();<br>}\n\n<div>c</div></pre><p>After</p>";
        assert_eq!(super::html_page_as_text(page), "See\n\n```\nfn a() {\n\tb();\n}\n\nc\n```\n\nAfter\n\n");
    }

    #[test]
    fn a_line_break_in_html_stays() {
        assert_eq!(tame("<p align=\"center\">\n  <b>One</b><br>\n  Two<br/>Three\n  <br />\n  Four<br><br>\n</p>\n"), "**One**<br>Two<br>Three<br>Four<br><br>\n");
        assert_eq!(tame("<h1>A<br>B</h1>\n\n<br>\n\n<br>\n<ul><li><br>a<br>b</li></ul>\n"), "# A<br>B\n\n\n- a<br>b\n");
        assert_eq!(tame("<p>a<br>\n<pre>b</pre>\nc <br> d<br>\n<ul><li>e<br>\nf</li></ul></p>\n"), "a<br>\n```\nb\n```\nc <br>d<br>\n\n- e<br>f\n");
        // (a page has a paragraph for each)
        assert_eq!(super::html_page_as_text("<p>a<br>b</p>"), "a\n\nb\n\n");
    }

    #[test]
    fn a_heading_inside_a_link_does_not_cut_a_letter_in_two() {
        // the link's start was at byte 3 of "   "; the heading's "# " is 2 bytes, and "Я" is 2 bytes more
        assert_eq!(tame("<p>   <a href=\"x\"><h1>Я</h1></a></p>
"), "# Я
");
        assert_eq!(tame("<div><a href=\"x\"> <h2>t</h2></a></div>
"), "## t
");
    }

    #[test]
    fn a_tag_under_a_paragraph_line_is_part_of_the_paragraph_unless_it_is_a_block_tag() {
        assert_eq!(tame("line\n<a href=\"x\">y</a>\n"), "line\n<a href=\"x\">y</a>\n");
        assert_eq!(tame("line\n<div>y</div>\n"), "line\ny\n");
    }

    #[test]
    fn reads_with_or_without_bom() {
        let dir = std::env::temp_dir().join(format!("rf-md-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.md");
        std::fs::write(&f, "\u{feff}# Başlık\n\n- bir").unwrap();
        assert_eq!(super::read(&f).unwrap(), "# Başlık\n\n- bir");
        // `echo "# Başlık" > README.md` in Windows PowerShell writes UTF-16, and an old editor its own code page
        let wide: Vec<u8> = "\u{feff}# Başlık".encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(&f, wide).unwrap();
        assert_eq!(super::read(&f).unwrap(), "# Başlık");
        std::fs::write(&f, b"# Ba\xfel\xfdk\n\nya\xf0mur ya\xf0\xfdyor").unwrap();
        assert_eq!(super::read(&f).unwrap(), "# Başlık\n\nyağmur yağıyor");
        // a long file that is cut inside a letter stays UTF-8
        std::fs::write(&f, "a".repeat(super::READ_MAX - 1) + "ş").unwrap();
        assert_eq!(super::read(&f).unwrap().len(), super::READ_MAX - 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

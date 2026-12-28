//! Rich text subset parsed from Windows `HTML Format` clipboard data.
//!
//! Dimple keeps copied text as plain text for history keys, search and
//! clipboard round-trips, while preserving common inline formatting (colors,
//! background, bold/italic/underline, font family/size) so the history preview
//! and pinned text keep syntax highlighting such as copied VS Code code.

/// Upper bound for HTML input accepted by [`RichTextDoc::from_html`].
pub const MAX_RICH_HTML_BYTES: usize = 1024 * 1024;
/// Upper bound for visible characters accepted by [`RichTextDoc::from_html`].
pub const MAX_RICH_TEXT_CHARS: usize = 200_000;
/// Upper bound for the source HTML fragment kept for clipboard round-trips.
pub const MAX_RICH_HTML_FRAGMENT_BYTES: usize = 512 * 1024;

/// Inline style for one rich-text span. Colors use `0xFFRRGGBB`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RichTextStyle {
    pub foreground: Option<u32>,
    pub background: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub font_family: Option<String>,
    pub font_size_px: Option<u32>,
}

/// A contiguous run of text sharing one style. Text may contain `\n`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RichTextSpan {
    pub text: String,
    pub style: RichTextStyle,
}

/// Plain text plus an optional styled representation parsed from CF_HTML.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RichTextDoc {
    /// Plain Unicode text used for history keys and plain clipboard fallback.
    pub plain: String,
    pub spans: Vec<RichTextSpan>,
    /// Document-level defaults inherited from the outer wrapper.
    pub foreground: Option<u32>,
    pub background: Option<u32>,
    pub font_family: Option<String>,
    pub font_size_px: Option<u32>,
    /// Source CF_HTML fragment for round-tripping back to the clipboard.
    pub html_fragment: Option<String>,
}

impl RichTextDoc {
    /// Parses a `HTML Format` clipboard payload (CF_HTML) or a bare HTML
    /// fragment into a rich document. Returns `None` when the input is too
    /// large, empty, or carries no formatting worth preserving.
    pub fn from_html(raw: &str, plain_fallback: &str) -> Option<Self> {
        if raw.len() > MAX_RICH_HTML_BYTES {
            return None;
        }
        let fragment = extract_fragment(raw)?;
        if fragment.is_empty() {
            return None;
        }
        let parsed = parse_fragment(fragment)?;
        if parsed.spans.is_empty() || !parsed.styled {
            return None;
        }
        let plain = if plain_fallback.trim().is_empty() {
            join_spans(&parsed.spans).trim_end_matches('\n').to_owned()
        } else {
            plain_fallback.to_owned()
        };
        if plain.is_empty() {
            return None;
        }
        let html_fragment = if fragment.len() <= MAX_RICH_HTML_FRAGMENT_BYTES {
            Some(fragment.to_owned())
        } else {
            None
        };
        Some(Self {
            plain,
            spans: parsed.spans,
            foreground: parsed.foreground,
            background: parsed.background,
            font_family: parsed.font_family,
            font_size_px: parsed.font_size_px,
            html_fragment,
        })
    }

    /// Concatenates all span text.
    pub fn styled_text(&self) -> String {
        join_spans(&self.spans)
    }

    /// Rebuilds an HTML fragment suitable for HTML Format clipboard output.
    pub fn to_html_fragment(&self) -> String {
        if let Some(fragment) = self.html_fragment.as_ref() {
            return fragment.clone();
        }
        let mut out = String::from("<div>");
        for span in &self.spans {
            let mut css = String::new();
            if let Some(color) = span.style.foreground {
                css.push_str(&format!("color:#{:06x};", color & 0x00FF_FFFF));
            }
            if span.style.bold {
                css.push_str("font-weight:bold;");
            }
            if span.style.italic {
                css.push_str("font-style:italic;");
            }
            if span.style.underline {
                css.push_str("text-decoration:underline;");
            }
            if let Some(family) = span.style.font_family.as_deref() {
                css.push_str(&format!("font-family:{};", escape_html(family)));
            }
            let text = escape_html(&span.text)
                .replace('\n', "<br>")
                .replace(' ', "&nbsp;");
            if css.is_empty() {
                out.push_str(&text);
            } else {
                out.push_str(&format!("<span style=\"{css}\">{text}</span>"));
            }
        }
        out.push_str("</div>");
        out
    }

    /// Maps this document's per-character styling onto edited text while the
    /// caller keeps using the existing plain multi-line text editor.
    ///
    /// Unchanged prefix/suffix characters keep their original resolved style.
    /// Inserted/replaced characters inherit the style of the first replaced
    /// old character, or the adjacent character for a pure insertion. The
    /// source HTML fragment is dropped because it no longer describes the
    /// edited text; clipboard output regenerates HTML from the new spans.
    pub fn with_edited_text(&self, old_text: &str, new_text: &str) -> Option<Self> {
        if self.spans.is_empty() || new_text.is_empty() {
            return None;
        }
        let old_chars: Vec<char> = old_text.chars().collect();
        let new_chars: Vec<char> = new_text.chars().collect();
        let default_style = self.resolve_span_style(&RichTextStyle::default());
        let mut styles = Vec::with_capacity(old_chars.len());
        for span in &self.spans {
            let style = self.resolve_span_style(&span.style);
            for _ in span.text.chars() {
                if styles.len() >= old_chars.len() {
                    break;
                }
                styles.push(style.clone());
            }
            if styles.len() >= old_chars.len() {
                break;
            }
        }
        styles.resize(old_chars.len(), default_style.clone());

        let prefix = old_chars
            .iter()
            .zip(new_chars.iter())
            .take_while(|(old, new)| old == new)
            .count();
        let mut suffix = 0usize;
        while suffix < old_chars.len().saturating_sub(prefix)
            && suffix < new_chars.len().saturating_sub(prefix)
            && old_chars[old_chars.len() - 1 - suffix] == new_chars[new_chars.len() - 1 - suffix]
        {
            suffix += 1;
        }
        let replaced_len = old_chars.len() - prefix - suffix;
        let inserted_len = new_chars.len() - prefix - suffix;
        let inserted_style = if replaced_len > 0 {
            styles.get(prefix).cloned().unwrap_or(default_style)
        } else if prefix > 0 {
            styles.get(prefix - 1).cloned().unwrap_or(default_style)
        } else if let Some(style) = styles.first() {
            style.clone()
        } else {
            default_style
        };

        let mut new_styles = Vec::with_capacity(new_chars.len());
        new_styles.extend_from_slice(&styles[..prefix]);
        new_styles.extend(std::iter::repeat_n(inserted_style, inserted_len));
        new_styles.extend_from_slice(&styles[old_chars.len() - suffix..]);

        let mut spans: Vec<RichTextSpan> = Vec::new();
        for (character, style) in new_chars.into_iter().zip(new_styles) {
            if let Some(last) = spans.last_mut()
                && last.style == style
            {
                last.text.push(character);
            } else {
                spans.push(RichTextSpan {
                    text: character.to_string(),
                    style,
                });
            }
        }
        Some(Self {
            plain: new_text.to_owned(),
            spans,
            foreground: self.foreground,
            background: self.background,
            font_family: self.font_family.clone(),
            font_size_px: self.font_size_px,
            html_fragment: None,
        })
    }

    fn resolve_span_style(&self, style: &RichTextStyle) -> RichTextStyle {
        RichTextStyle {
            foreground: style.foreground.or(self.foreground),
            background: style.background.or(self.background),
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            font_family: style
                .font_family
                .clone()
                .or_else(|| self.font_family.clone()),
            font_size_px: style.font_size_px.or(self.font_size_px),
        }
    }
}

fn join_spans(spans: &[RichTextSpan]) -> String {
    let mut out = String::new();
    for span in spans {
        out.push_str(&span.text);
    }
    out
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Extracts the HTML fragment from CF_HTML.
fn extract_fragment(raw: &str) -> Option<&str> {
    let start = header_offset(raw, "StartFragment");
    let end = header_offset(raw, "EndFragment");
    if let (Some(start), Some(end)) = (start, end)
        && start < end
        && end <= raw.len()
        && raw.is_char_boundary(start)
        && raw.is_char_boundary(end)
    {
        let fragment = raw[start..end].trim();
        if !fragment.is_empty() {
            return Some(fragment);
        }
    }
    let start_marker = "<!--StartFragment-->";
    let end_marker = "<!--EndFragment-->";
    if let Some(start_index) = raw.find(start_marker) {
        let content_start = start_index + start_marker.len();
        let content_end = raw[content_start..]
            .find(end_marker)
            .map(|offset| content_start + offset)
            .unwrap_or(raw.len());
        let fragment = raw[content_start..content_end].trim();
        if !fragment.is_empty() {
            return Some(fragment);
        }
    }
    let trimmed = raw.trim();
    if trimmed.contains('<') {
        Some(trimmed)
    } else {
        None
    }
}

fn header_offset(raw: &str, key: &str) -> Option<usize> {
    for line in raw.lines().take(32) {
        let Some((name, value)) = line.split_once(':') else {
            if line.trim_start().starts_with('<') {
                break;
            }
            continue;
        };
        if name.trim().eq_ignore_ascii_case(key) {
            return value.trim().parse::<usize>().ok();
        }
        if name.trim().starts_with('<') {
            break;
        }
    }
    None
}

struct ParsedFragment {
    spans: Vec<RichTextSpan>,
    styled: bool,
    foreground: Option<u32>,
    background: Option<u32>,
    font_family: Option<String>,
    font_size_px: Option<u32>,
}

#[derive(Clone)]
struct StackEntry {
    name: String,
    style: RichTextStyle,
    preserve_ws: bool,
}

struct Builder {
    spans: Vec<RichTextSpan>,
    chars: usize,
    styled: bool,
    pending_space: bool,
    foreground: Option<u32>,
    background: Option<u32>,
    font_family: Option<String>,
    font_size_px: Option<u32>,
}

impl Builder {
    fn new() -> Self {
        Self {
            spans: Vec::new(),
            chars: 0,
            styled: false,
            pending_space: false,
            foreground: None,
            background: None,
            font_family: None,
            font_size_px: None,
        }
    }

    fn push_raw(&mut self, style: &RichTextStyle, text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        let count = text.chars().count();
        if self.chars + count > MAX_RICH_TEXT_CHARS {
            return false;
        }
        if let Some(last) = self.spans.last_mut()
            && last.style == *style
        {
            last.text.push_str(text);
            self.chars += count;
            return true;
        }
        self.spans.push(RichTextSpan {
            text: text.to_owned(),
            style: style.clone(),
        });
        self.chars += count;
        true
    }

    fn push_newline(&mut self, style: &RichTextStyle) -> bool {
        self.pending_space = false;
        self.push_raw(style, "\n")
    }

    fn ends_with_newline_or_empty(&self) -> bool {
        self.spans
            .last()
            .and_then(|span| span.text.chars().last())
            .is_none_or(|last| last == '\n')
    }

    fn ends_with_space_or_newline(&self) -> bool {
        self.spans
            .last()
            .and_then(|span| span.text.chars().last())
            .is_none_or(|last| last == '\n' || last == ' ')
    }

    fn ensure_line_start(&mut self, style: &RichTextStyle) -> bool {
        if self.ends_with_newline_or_empty() {
            true
        } else {
            self.push_newline(style)
        }
    }

    fn ensure_line_end(&mut self, style: &RichTextStyle) -> bool {
        if self.ends_with_newline_or_empty() {
            true
        } else {
            self.push_newline(style)
        }
    }

    fn push_text(&mut self, style: &RichTextStyle, text: &str, preserve_ws: bool) -> bool {
        if preserve_ws {
            if self.pending_space {
                self.pending_space = false;
                if !self.ends_with_space_or_newline() && !self.push_raw(style, " ") {
                    return false;
                }
            }
            let mut chunk = String::new();
            let mut chars = text.chars().peekable();
            while let Some(ch) = chars.next() {
                match ch {
                    '\r' => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                        chunk.push('\n');
                    }
                    '\t' => chunk.push_str("    "),
                    '\u{00A0}' => chunk.push(' '),
                    other => chunk.push(other),
                }
                if chunk.len() >= 4096 {
                    if !self.push_raw(style, &chunk) {
                        return false;
                    }
                    chunk.clear();
                }
            }
            return self.push_raw(style, &chunk);
        }
        let mut chunk = String::new();
        for ch in text.chars() {
            if ch.is_whitespace() {
                self.pending_space = true;
                continue;
            }
            if self.pending_space {
                self.pending_space = false;
                let at_line_start = chunk.is_empty() && self.ends_with_space_or_newline();
                let after_space = chunk.ends_with([' ', '\n']);
                if !at_line_start && !after_space {
                    chunk.push(' ');
                }
            }
            chunk.push(ch);
            if chunk.len() >= 4096 {
                if !self.push_raw(style, &chunk) {
                    return false;
                }
                chunk.clear();
            }
        }
        self.push_raw(style, &chunk)
    }
}

fn parse_fragment(fragment: &str) -> Option<ParsedFragment> {
    let mut builder = Builder::new();
    let mut stack = vec![StackEntry {
        name: String::new(),
        style: RichTextStyle::default(),
        preserve_ws: false,
    }];
    let mut ignore_depth = 0usize;
    let bytes = fragment.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'<' {
            if fragment[index..].starts_with("<!--") {
                if let Some(end) = fragment[index + 4..].find("-->") {
                    index += 4 + end + 3;
                    continue;
                }
                break;
            }
            let Some(tag_end) = find_tag_end(bytes, index + 1) else {
                break;
            };
            let inner = fragment[index + 1..tag_end].trim();
            index = tag_end + 1;
            if inner.is_empty() || inner.starts_with('!') || inner.starts_with('?') {
                continue;
            }
            let closing = inner.starts_with('/');
            let body = if closing {
                inner[1..].trim_start()
            } else {
                inner
            };
            let self_closing = body.ends_with('/');
            let body = body.trim_end_matches('/').trim();
            let name_end = body
                .find(|ch: char| ch.is_whitespace())
                .unwrap_or(body.len());
            let name = body[..name_end].to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            if matches!(name.as_str(), "style" | "script" | "head" | "title") {
                if closing {
                    ignore_depth = ignore_depth.saturating_sub(1);
                } else if !self_closing {
                    ignore_depth += 1;
                }
                continue;
            }
            if ignore_depth > 0 {
                continue;
            }
            let attrs = &body[name_end..];
            if closing {
                if let Some(position) = stack.iter().rposition(|entry| entry.name == name) {
                    let was_block = is_block_tag(&name);
                    let current_style = stack
                        .last()
                        .map(|entry| entry.style.clone())
                        .unwrap_or_default();
                    stack.truncate(position);
                    if stack.is_empty() {
                        stack.push(StackEntry {
                            name: String::new(),
                            style: RichTextStyle::default(),
                            preserve_ws: false,
                        });
                    }
                    if was_block && !builder.ensure_line_end(&current_style) {
                        return None;
                    }
                }
                continue;
            }
            if name == "br" {
                let style = stack.last()?.style.clone();
                if !builder.push_newline(&style) {
                    return None;
                }
                continue;
            }
            let parent = stack.last()?;
            let mut style = parent.style.clone();
            let mut preserve_ws = parent.preserve_ws || name == "pre";
            let mut styled_here = false;
            apply_tag_style(&name, attrs, &mut style, &mut preserve_ws, &mut styled_here);
            if styled_here {
                builder.styled = true;
            }
            if stack.len() == 1 {
                if builder.foreground.is_none() {
                    builder.foreground = style.foreground;
                }
                if builder.background.is_none() {
                    builder.background = style.background;
                }
                if builder.font_family.is_none() {
                    builder.font_family = style.font_family.clone();
                }
                if builder.font_size_px.is_none() {
                    builder.font_size_px = style.font_size_px;
                }
            }
            if is_block_tag(&name) && !builder.ensure_line_start(&style) {
                return None;
            }
            if !self_closing && !is_void_tag(&name) {
                stack.push(StackEntry {
                    name,
                    style,
                    preserve_ws,
                });
            }
            continue;
        }
        let next_tag = fragment[index..]
            .find('<')
            .map(|offset| index + offset)
            .unwrap_or(bytes.len());
        if ignore_depth == 0 {
            let decoded = decode_entities(&fragment[index..next_tag]);
            let top = stack.last()?;
            if !builder.push_text(&top.style, &decoded, top.preserve_ws) {
                return None;
            }
        }
        index = next_tag;
    }
    while stack.len() > 1 {
        let entry = stack.pop();
        if let Some(entry) = entry
            && is_block_tag(&entry.name)
        {
            let style = stack.last()?.style.clone();
            if !builder.ensure_line_end(&style) {
                return None;
            }
        }
    }
    // Trim trailing blank lines produced by wrapper block tags while keeping
    // the source fragment intact for clipboard round-trips.
    while let Some(last) = builder.spans.last_mut() {
        let trimmed = last.text.trim_end_matches('\n').to_owned();
        if trimmed.is_empty() {
            builder.spans.pop();
        } else {
            last.text = trimmed;
            break;
        }
    }
    Some(ParsedFragment {
        spans: builder.spans,
        styled: builder.styled,
        foreground: builder.foreground,
        background: builder.background,
        font_family: builder.font_family,
        font_size_px: builder.font_size_px,
    })
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote = None;
    let mut index = start;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(quote_byte) => {
                if byte == quote_byte {
                    quote = None;
                }
            }
            None => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Some(index),
                _ => {}
            },
        }
        index += 1;
    }
    None
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "div" | "p" | "li" | "tr" | "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote"
    )
}

fn is_void_tag(name: &str) -> bool {
    matches!(
        name,
        "br" | "hr"
            | "img"
            | "meta"
            | "link"
            | "input"
            | "col"
            | "area"
            | "base"
            | "embed"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn apply_tag_style(
    name: &str,
    attrs: &str,
    style: &mut RichTextStyle,
    preserve_ws: &mut bool,
    styled: &mut bool,
) {
    match name {
        "b" | "strong" => {
            style.bold = true;
            *styled = true;
        }
        "i" | "em" => {
            style.italic = true;
            *styled = true;
        }
        "u" | "ins" => {
            style.underline = true;
            *styled = true;
        }
        "code" | "kbd" | "samp" if style.font_family.is_none() => {
            style.font_family = Some("Consolas".to_owned());
        }
        _ => {}
    }
    for (attr_name, value) in parse_attrs(attrs) {
        match attr_name.as_str() {
            "style" => {
                if apply_css_style(&value, style, preserve_ws) {
                    *styled = true;
                }
            }
            "color" => {
                if let Some(color) = parse_css_color(&value) {
                    style.foreground = Some(color);
                    *styled = true;
                }
            }
            "bgcolor" => {
                if let Some(color) = parse_css_color(&value) {
                    style.background = Some(color);
                    *styled = true;
                }
            }
            "face" => {
                if let Some(family) = normalize_font_family(&value) {
                    style.font_family = Some(family);
                    *styled = true;
                }
            }
            _ => {}
        }
    }
}

fn parse_attrs(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'/') {
            index += 1;
        }
        let name_start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        if index == name_start {
            index += 1;
            continue;
        }
        let name = text[name_start..index].to_ascii_lowercase();
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'=' {
            out.push((name, String::new()));
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let quote = bytes[index];
        let value = if quote == b'"' || quote == b'\'' {
            index += 1;
            let value_start = index;
            while index < bytes.len() && bytes[index] != quote {
                index += 1;
            }
            let value_end = index;
            if index < bytes.len() {
                index += 1;
            }
            &text[value_start..value_end]
        } else {
            let value_start = index;
            while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            &text[value_start..index]
        };
        out.push((name, decode_entities(value)));
    }
    out
}

fn apply_css_style(css: &str, style: &mut RichTextStyle, preserve_ws: &mut bool) -> bool {
    let mut applied = false;
    for declaration in css.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let lower = value.to_ascii_lowercase();
        match name.as_str() {
            "color" => {
                if let Some(color) = parse_css_color(value) {
                    style.foreground = Some(color);
                    applied = true;
                }
            }
            "background" | "background-color" => {
                // `background` may contain shorthand; take the first color.
                let token = value.split_whitespace().find(|part| {
                    part.starts_with('#') || part.to_ascii_lowercase().starts_with("rgb")
                });
                if let Some(color) = token.and_then(parse_css_color) {
                    style.background = Some(color);
                    applied = true;
                }
            }
            "font-weight" => {
                let bold = lower == "bold"
                    || lower == "bolder"
                    || lower.parse::<u32>().is_ok_and(|weight| weight >= 600);
                style.bold = bold;
                applied = true;
            }
            "font-style" => {
                style.italic = lower.starts_with("italic") || lower.starts_with("oblique");
                applied = true;
            }
            "text-decoration" | "text-decoration-line" => {
                style.underline = lower.contains("underline");
                applied = true;
            }
            "font-family" => {
                if let Some(family) = normalize_font_family(value) {
                    style.font_family = Some(family);
                    applied = true;
                }
            }
            "font-size" => {
                if let Some(size) = parse_font_size_px(value) {
                    style.font_size_px = Some(size);
                    applied = true;
                }
            }
            "white-space" => {
                if matches!(lower.as_str(), "pre" | "pre-wrap" | "break-spaces") {
                    *preserve_ws = true;
                }
            }
            _ => {}
        }
    }
    applied
}

fn normalize_font_family(value: &str) -> Option<String> {
    let first = value.split(',').next()?.trim();
    let trimmed = first.trim_matches(|ch| ch == '\'' || ch == '"').trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '<' && *ch != '>')
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn parse_font_size_px(value: &str) -> Option<u32> {
    let lower = value.trim().to_ascii_lowercase();
    let (number, factor) = if let Some(number) = lower.strip_suffix("px") {
        (number, 1.0)
    } else {
        let number = lower.strip_suffix("pt")?;
        (number, 96.0 / 72.0)
    };
    let parsed = number.trim().parse::<f32>().ok()?;
    let px = (parsed * factor).round() as i64;
    (8..=48).contains(&px).then_some(px as u32)
}

/// Parses CSS hex/rgb() colors and common color names into `0xFFRRGGBB`.
pub fn parse_css_color(value: &str) -> Option<u32> {
    let value = value.trim().to_ascii_lowercase();
    if let Some(hex) = value.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    if let Some(rest) = value.strip_prefix("rgb(").and_then(|v| v.strip_suffix(')')) {
        let mut parts = rest.split(',').map(|part| part.trim().parse::<u32>().ok());
        let (Some(Some(r)), Some(Some(g)), Some(Some(b))) =
            (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        if r <= 255 && g <= 255 && b <= 255 {
            return Some(0xFF00_0000 | (r << 16) | (g << 8) | b);
        }
        return None;
    }
    if let Some(rest) = value
        .strip_prefix("rgba(")
        .and_then(|v| v.strip_suffix(')'))
    {
        let mut parts = rest.split(',').map(|part| part.trim().parse::<f32>().ok());
        let (Some(Some(r)), Some(Some(g)), Some(Some(b)), Some(Some(alpha))) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        if alpha <= 0.0 {
            return None;
        }
        if (0.0..=255.0).contains(&r) && (0.0..=255.0).contains(&g) && (0.0..=255.0).contains(&b) {
            return Some(
                0xFF00_0000
                    | ((r.round() as u32) << 16)
                    | ((g.round() as u32) << 8)
                    | (b.round() as u32),
            );
        }
        return None;
    }
    match value.as_str() {
        "black" => Some(0xFF00_0000),
        "white" => Some(0xFFFF_FFFF),
        "red" => Some(0xFFFF_0000),
        "green" => Some(0xFF00_8000),
        "lime" => Some(0xFF00_FF00),
        "blue" => Some(0xFF00_00FF),
        "yellow" => Some(0xFFFF_FF00),
        "orange" => Some(0xFFFF_A500),
        "purple" => Some(0xFF80_0080),
        "fuchsia" | "magenta" => Some(0xFFFF_00FF),
        "aqua" | "cyan" => Some(0xFF00_FFFF),
        "teal" => Some(0xFF00_8080),
        "navy" => Some(0xFF00_0080),
        "maroon" => Some(0xFF80_0000),
        "olive" => Some(0xFF80_8000),
        "silver" => Some(0xFFC0_C0C0),
        "gray" | "grey" => Some(0xFF80_8080),
        "transparent" | "inherit" | "initial" => None,
        _ => None,
    }
}

fn parse_hex_color(hex: &str) -> Option<u32> {
    let bytes = hex.as_bytes();
    let nibble = |byte: u8| -> Option<u32> {
        match byte {
            b'0'..=b'9' => Some(u32::from(byte - b'0')),
            b'a'..=b'f' => Some(u32::from(byte - b'a' + 10)),
            b'A'..=b'F' => Some(u32::from(byte - b'A' + 10)),
            _ => None,
        }
    };
    match bytes.len() {
        3 => {
            // Length is measured in bytes, so never use byte slices here:
            // malformed clipboard HTML may contain multi-byte UTF-8. Decode
            // the three ASCII nibbles through checked byte access instead.
            let r = nibble(*bytes.first()?)? as u8;
            let g = nibble(*bytes.get(1)?)? as u8;
            let b = nibble(*bytes.get(2)?)? as u8;
            Some(
                0xFF00_0000
                    | (u32::from(r * 17) << 16)
                    | (u32::from(g * 17) << 8)
                    | u32::from(b * 17),
            )
        }
        6 => {
            if !bytes.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            Some(0xFF00_0000 | rgb)
        }
        8 => {
            if !bytes.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let rgba = u32::from_str_radix(hex, 16).ok()?;
            let alpha = (rgba >> 24) & 0xFF;
            if alpha == 0 {
                return None;
            }
            Some(0xFF00_0000 | (rgba & 0x00FF_FFFF))
        }
        _ => None,
    }
}

/// Decodes common HTML entities in text or attribute values.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some((entity, consumed)) = parse_entity(after) {
            out.push(entity);
            rest = &after[consumed..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn parse_entity(after: &str) -> Option<(char, usize)> {
    let semicolon = after.find(';')?;
    if semicolon == 0 || semicolon > 12 {
        return None;
    }
    let entity = &after[..semicolon];
    let decoded = match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" | "#39" => '\'',
        "nbsp" => ' ',
        "copy" => '©',
        "reg" => '®',
        "hellip" => '…',
        "mdash" => '—',
        "ndash" => '–',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "middot" => '·',
        "bull" => '•',
        _ => {
            if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                char::from_u32(u32::from_str_radix(hex, 16).ok()?)?
            } else {
                let decimal = entity.strip_prefix('#')?;
                char::from_u32(decimal.parse::<u32>().ok()?)?
            }
        }
    };
    Some((decoded, semicolon + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vscode_html(fragment: &str) -> String {
        let header = "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000999\r\nStartFragment:0000000141\r\nEndFragment:0000000999\r\n";
        let prefix = format!("{header}<html><body>\r\n<!--StartFragment-->");
        let start = prefix.len();
        let end = start + fragment.len();
        format!(
            "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000999\r\nStartFragment:{start:010}\r\nEndFragment:{end:010}\r\n<html><body>\r\n<!--StartFragment-->{fragment}<!--EndFragment-->\r\n</body></html>"
        )
    }

    #[test]
    fn parses_vscode_code_highlighting_and_background() {
        let fragment = concat!(
            "<div style=\"color: #d4d4d4;background-color: #1e1e1e;",
            "font-family: Consolas, 'Courier New', monospace;font-size: 14px;white-space: pre;\">",
            "<div><span style=\"color: #569cd6;\">const</span> ",
            "<span style=\"color: #9cdcfe;\">value</span> ",
            "<span style=\"color: #d4d4d4;\">=</span> ",
            "<span style=\"color: #b5cea8;\">42</span>;</div>",
            "<div><span style=\"color: #c586c0;font-weight: bold;\">return</span> value;</div>",
            "</div>"
        );
        let raw = vscode_html(fragment);
        let doc =
            RichTextDoc::from_html(&raw, "const value = 42;\nreturn value;").expect("rich doc");
        assert_eq!(doc.plain, "const value = 42;\nreturn value;");
        assert_eq!(doc.foreground, Some(0xFFD4D4D4));
        assert_eq!(doc.background, Some(0xFF1E1E1E));
        assert_eq!(doc.font_family.as_deref(), Some("Consolas"));
        assert_eq!(doc.font_size_px, Some(14));
        let rendered = doc.styled_text();
        assert_eq!(rendered, "const value = 42;\nreturn value;");
        assert_eq!(doc.spans[0].text, "const");
        assert_eq!(doc.spans[0].style.foreground, Some(0xFF569CD6));
        assert!(doc.spans.iter().any(|span| span.text == "return"
            && span.style.foreground == Some(0xFFC586C0)
            && span.style.bold));
        assert!(doc.html_fragment.is_some());
        let rebuilt = doc.to_html_fragment();
        assert!(rebuilt.contains("#569cd6"));
    }

    #[test]
    fn plain_spanless_html_is_not_treated_as_rich() {
        let raw = vscode_html("<div>hello world</div>");
        assert!(RichTextDoc::from_html(&raw, "hello world").is_none());
    }

    #[test]
    fn decodes_entities_and_handles_breaks_and_bold_italic() {
        let html = "<div><b>hi &amp; bye</b><br><i>&lt;x&gt;</i></div>";
        let doc = RichTextDoc::from_html(html, "").expect("rich");
        assert_eq!(doc.plain, "hi & bye\n<x>");
        assert_eq!(doc.styled_text(), "hi & bye\n<x>");
        assert!(
            doc.spans
                .iter()
                .any(|span| span.style.bold && span.text.contains("hi & bye"))
        );
        assert!(
            doc.spans
                .iter()
                .any(|span| span.style.italic && span.text.contains("<x>"))
        );
    }

    #[test]
    fn parses_css_colors_variants() {
        assert_eq!(parse_css_color("#fff"), Some(0xFFFF_FFFF));
        assert_eq!(parse_css_color("#1e1e1e"), Some(0xFF1E_1E1E));
        assert_eq!(parse_css_color("#éa"), None);
        assert_eq!(parse_css_color("#8é"), None);
        assert_eq!(parse_css_color("#é8"), None);
        assert_eq!(parse_css_color("#ééé"), None);
        assert_eq!(parse_css_color("rgb(86, 156, 214)"), Some(0xFF56_9CD6));
        assert_eq!(parse_css_color("rgba(255, 0, 0, 0.5)"), Some(0xFFFF_0000));
        assert_eq!(parse_css_color("rgba(255, 0, 0, 0)"), None);
        assert_eq!(parse_css_color("red"), Some(0xFFFF_0000));
        assert_eq!(parse_css_color("not-a-color"), None);
    }

    #[test]
    fn malformed_unicode_color_in_clipboard_html_is_ignored_without_panicking() {
        for color in ["#éa", "#8é", "#é8", "#ééé"] {
            let html = format!("<span style=\"color:{color}\">x</span>");
            assert_eq!(parse_css_color(color), None);
            assert!(RichTextDoc::from_html(&html, "x").is_none());
        }
    }

    #[test]
    fn refuses_oversized_html_fallback() {
        let huge = "x".repeat(MAX_RICH_HTML_BYTES + 1);
        assert!(RichTextDoc::from_html(&huge, "plain").is_none());
    }

    #[test]
    fn edited_text_keeps_rich_styles_and_maps_insertions() {
        let style = |foreground, bold, italic| RichTextStyle {
            foreground,
            bold,
            italic,
            ..RichTextStyle::default()
        };
        let doc = RichTextDoc {
            plain: "let value = 1;".to_owned(),
            spans: vec![
                RichTextSpan {
                    text: "let ".to_owned(),
                    style: style(Some(0xFF11_2233), false, false),
                },
                RichTextSpan {
                    text: "value".to_owned(),
                    style: style(Some(0xFF44_5566), true, false),
                },
                RichTextSpan {
                    text: " = ".to_owned(),
                    style: style(None, false, false),
                },
                RichTextSpan {
                    text: "1;".to_owned(),
                    style: style(Some(0xFF77_8899), false, true),
                },
            ],
            foreground: Some(0xFFAA_BBCC),
            background: Some(0xFF12_1212),
            font_family: Some("Consolas".to_owned()),
            font_size_px: Some(14),
            html_fragment: Some("<span>stale</span>".to_owned()),
        };

        let edited = doc
            .with_edited_text("let value = 1;", "let value = 12;")
            .expect("edited rich doc");
        assert_eq!(edited.plain, "let value = 12;");
        assert_eq!(edited.styled_text(), edited.plain);
        assert!(edited.html_fragment.is_none());
        let italic = edited
            .spans
            .iter()
            .find(|span| span.text.contains('2'))
            .expect("inserted digit span");
        assert!(italic.style.italic);
        assert_eq!(italic.style.foreground, Some(0xFF77_8899));
        assert!(
            edited
                .spans
                .iter()
                .any(|span| span.text.contains("value") && span.style.bold)
        );
        assert!(edited.to_html_fragment().contains("font-style:italic"));

        let replaced = doc
            .with_edited_text("let value = 1;", "let value = 2;")
            .expect("replaced rich doc");
        assert_eq!(replaced.styled_text(), "let value = 2;");
        assert!(
            replaced
                .spans
                .iter()
                .any(|span| span.text.contains('2') && span.style.italic)
        );

        let deleted = doc
            .with_edited_text("let value = 1;", "let value = 1")
            .expect("deleted rich doc");
        assert_eq!(deleted.styled_text(), "let value = 1");
        assert!(
            deleted
                .spans
                .iter()
                .any(|span| span.text.contains("value") && span.style.bold)
        );
    }
}

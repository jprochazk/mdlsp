use std::collections::HashMap;
use std::ops::Range;

use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Represents a parsed Markdown heading and its enclosing section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// Heading depth from 1 to 6.
    pub level: u8,
    /// Plain heading text with inline formatting removed.
    pub text: String,
    /// Heading text prefixed with `#` markers for symbol pickers.
    pub display_name: String,
    /// GitHub-style anchor slug, disambiguated with `-1`, `-2`, and so on.
    pub slug: String,
    /// Explicit custom anchor from `{#custom-id}`, if present.
    pub custom_id: Option<String>,
    /// Byte range of the heading line itself, excluding trailing newlines.
    pub heading_range: Range<usize>,
    /// Byte range from the start of the heading to the end of its section.
    pub section_range: Range<usize>,
}

fn parser_options() -> Options {
    Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_WIKILINKS
        | Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Extracts all headings from Markdown text and computes their slugs and section ranges.
pub fn extract_headings(text: &str) -> Vec<Heading> {
    let parser = Parser::new_ext(text, parser_options()).into_offset_iter();
    let mut headings = Vec::new();
    let mut slug_counts: HashMap<String, usize> = HashMap::new();

    let mut active: Option<(u8, Option<String>, Range<usize>, String)> = None;

    for (event, range) in parser {
        match event {
            Event::Start(Tag::Heading { level, id, .. }) => {
                let mut trimmed_end = range.end;
                let bytes = text.as_bytes();
                while trimmed_end > range.start
                    && matches!(bytes[trimmed_end - 1], b'\n' | b'\r')
                {
                    trimmed_end -= 1;
                }
                active = Some((
                    heading_level_u8(level),
                    id.map(|s| s.into_string()),
                    range.start..trimmed_end,
                    String::new(),
                ));
            }
            Event::Text(s) | Event::Code(s) => {
                if let Some((_, _, _, buf)) = active.as_mut() {
                    buf.push_str(&s);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((_, _, _, buf)) = active.as_mut() {
                    buf.push(' ');
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, custom_id, heading_range, raw_text)) = active.take() {
                    let clean_text = raw_text.trim().to_string();
                    let base_slug = slugify(&clean_text);
                    let count = slug_counts.entry(base_slug.clone()).or_insert(0);
                    let slug = if *count == 0 {
                        base_slug
                    } else {
                        format!("{base_slug}-{count}")
                    };
                    *count += 1;

                    let hashes = "#".repeat(level as usize);
                    let display_name = if clean_text.is_empty() {
                        hashes
                    } else {
                        format!("{hashes} {clean_text}")
                    };

                    headings.push(Heading {
                        level,
                        text: clean_text,
                        display_name,
                        slug,
                        custom_id,
                        heading_range: heading_range.clone(),
                        section_range: heading_range.start..text.len(),
                    });
                }
            }
            _ => {}
        }
    }

    // Close each section just before the next heading of equal or higher level.
    for i in 0..headings.len() {
        let level = headings[i].level;
        let heading_end = headings[i].heading_range.end;
        let mut section_end = text.len();
        for next in &headings[i + 1..] {
            if next.level <= level {
                section_end = next.heading_range.start;
                break;
            }
        }
        // Trim trailing newlines from section_end without shrinking below heading_range.end.
        let bytes = text.as_bytes();
        while section_end > heading_end && matches!(bytes[section_end - 1], b'\n' | b'\r') {
            section_end -= 1;
        }
        headings[i].section_range.end = section_end.max(heading_end);
    }

    headings
}

/// Converts heading text into a GitHub-compatible anchor slug.
pub fn slugify(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.trim().to_lowercase().chars() {
        if ch == ' ' {
            out.push('-');
        } else if ch == '-' || ch == '_' || ch.is_alphanumeric() {
            out.push(ch);
        }
    }
    out
}

fn collapse_hyphens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_hyphen = false;
    for ch in s.chars() {
        if ch == '-' {
            if !prev_hyphen && !out.is_empty() {
                out.push('-');
                prev_hyphen = true;
            }
        } else {
            out.push(ch);
            prev_hyphen = false;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Finds the heading that matches the given URL fragment.
pub fn find_heading<'a>(headings: &'a [Heading], fragment: &str) -> Option<&'a Heading> {
    let raw = fragment.trim_start_matches('#');
    let decoded = percent_decode_str(raw)
        .decode_utf8_lossy()
        .to_lowercase();
    if decoded.is_empty() {
        return None;
    }

    // 1. Exact match against explicit custom ID or GitHub slug.
    if let Some(h) = headings.iter().find(|h| {
        h.custom_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&decoded))
            || h.slug == decoded
    }) {
        return Some(h);
    }

    // 2. Match after slugifying the fragment (handles unescaped spaces or punctuation).
    let normalized = slugify(&decoded);
    if !normalized.is_empty()
        && let Some(h) = headings.iter().find(|h| h.slug == normalized)
    {
        return Some(h);
    }

    // 3. Fallback that collapses repeated hyphens (e.g. `#a-b` matching `## A & B`).
    let collapsed = collapse_hyphens(&normalized);
    if !collapsed.is_empty()
        && let Some(h) = headings
            .iter()
            .find(|h| collapse_hyphens(&h.slug) == collapsed)
    {
        return Some(h);
    }

    None
}

/// Finds the link destination under the given byte offset, if any.
pub fn link_at_offset(text: &str, byte_offset: usize) -> Option<String> {
    let parser = Parser::new_ext(text, parser_options()).into_offset_iter();
    let mut best: Option<(usize, String)> = None;
    let mut in_code = false;

    for (event, range) in parser {
        match event {
            Event::Start(Tag::Link { dest_url, .. })
            | Event::Start(Tag::Image { dest_url, .. }) => {
                if range.start <= byte_offset && byte_offset < range.end {
                    let len = range.end - range.start;
                    if best.as_ref().is_none_or(|(best_len, _)| len <= *best_len) {
                        best = Some((len, dest_url.into_string()));
                    }
                }
            }
            Event::Start(Tag::CodeBlock(_)) | Event::Code(_)
                if range.start <= byte_offset && byte_offset < range.end =>
            {
                in_code = true;
            }
            _ => {}
        }
    }

    if let Some((_, url)) = best {
        return Some(url);
    }

    if in_code {
        return None;
    }

    // Fallback: check if the cursor is on a link reference definition (`[label]: dest`).
    ref_definition_at_offset(text, byte_offset)
}

/// Extracts the destination from a Markdown link reference definition on the cursor's line.
fn ref_definition_at_offset(text: &str, byte_offset: usize) -> Option<String> {
    let clamped = byte_offset.min(text.len());
    let line_start = text[..clamped].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[clamped..]
        .find('\n')
        .map(|i| clamped + i)
        .unwrap_or(text.len());
    let line = text[line_start..line_end].trim_end_matches('\r');
    let col = clamped - line_start;

    let indent = line.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    if !rest.starts_with('[') {
        return None;
    }
    let close_bracket = rest.find("]:")?;
    if close_bracket <= 1 {
        return None;
    }
    let after_colon = &rest[close_bracket + 2..];
    let ws = after_colon
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    let dest_slice = &after_colon[ws..];
    if dest_slice.is_empty() {
        return None;
    }

    let (dest, dest_end_in_slice) = if let Some(inner) = dest_slice.strip_prefix('<') {
        let end = inner.find('>')?;
        (&inner[..end], end + 2)
    } else {
        let end = dest_slice
            .find(|c: char| c.is_whitespace())
            .unwrap_or(dest_slice.len());
        (&dest_slice[..end], end)
    };

    if dest.is_empty() {
        return None;
    }

    let def_start = indent;
    let def_end = indent + close_bracket + 2 + ws + dest_end_in_slice;
    if col >= def_start && col < def_end {
        Some(dest.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_headings_and_disambiguates_duplicate_slugs() {
        let md = "# Top\n\n## Foo & Bar\n\ntext\n\n## Foo & Bar\n\n### Sub {#my-id}\n";
        let headings = extract_headings(md);
        assert_eq!(headings.len(), 4);
        assert_eq!(headings[0].slug, "top");
        assert_eq!(headings[0].display_name, "# Top");
        assert_eq!(headings[1].slug, "foo--bar");
        assert_eq!(headings[2].slug, "foo--bar-1");
        assert_eq!(headings[3].slug, "sub");
        assert_eq!(headings[3].custom_id.as_deref(), Some("my-id"));

        assert_eq!(find_heading(&headings, "foo--bar").unwrap().slug, "foo--bar");
        assert_eq!(
            find_heading(&headings, "foo-bar").unwrap().slug,
            "foo--bar"
        );
        assert_eq!(
            find_heading(&headings, "foo--bar-1").unwrap().slug,
            "foo--bar-1"
        );
        assert_eq!(find_heading(&headings, "my-id").unwrap().slug, "sub");
    }

    #[test]
    fn finds_inline_reference_image_wikilink_and_refdef() {
        let md = "\
[thing](./thing.md)
[ref][myref]
![img](./pic.png)
[[notes#sec|Notes]]

[myref]: ./other.md#head
";
        let off1 = md.find("./thing.md").unwrap();
        assert_eq!(link_at_offset(md, off1).as_deref(), Some("./thing.md"));
        let off1_label = md.find("thing").unwrap();
        assert_eq!(
            link_at_offset(md, off1_label).as_deref(),
            Some("./thing.md")
        );

        let off2 = md.find("myref").unwrap();
        assert_eq!(
            link_at_offset(md, off2).as_deref(),
            Some("./other.md#head")
        );

        let off3 = md.find("./pic.png").unwrap();
        assert_eq!(link_at_offset(md, off3).as_deref(), Some("./pic.png"));

        let off4 = md.find("notes#sec").unwrap();
        assert_eq!(link_at_offset(md, off4).as_deref(), Some("notes#sec"));

        let off5 = md.find("./other.md#head").unwrap();
        assert_eq!(
            link_at_offset(md, off5).as_deref(),
            Some("./other.md#head")
        );
    }

    #[test]
    fn ignores_links_inside_code_blocks() {
        let md = "```\n[ref]: ./thing.md\n[a](./b.md)\n```\n";
        let off = md.find("./thing.md").unwrap();
        assert_eq!(link_at_offset(md, off), None);
        let off2 = md.find("./b.md").unwrap();
        assert_eq!(link_at_offset(md, off2), None);
    }
}

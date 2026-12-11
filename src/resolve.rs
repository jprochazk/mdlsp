use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use lsp_types::{Location, Position, Range, Uri};
use percent_encoding::percent_decode_str;
use url::Url;

use crate::markdown::{Heading, extract_headings, find_heading};
use crate::position::{Encoding, LineIndex};

/// Holds the in-memory state of an open Markdown buffer.
#[derive(Debug, Clone)]
pub struct OpenDocument {
    pub uri: Uri,
    pub path: Option<PathBuf>,
    pub canonical_path: Option<PathBuf>,
    pub text: String,
    pub line_index: LineIndex,
    pub headings: Vec<Heading>,
}

impl OpenDocument {
    /// Creates an open document entry from its URI and text content.
    pub fn new(uri: Uri, text: String) -> Self {
        let path = uri_to_path(&uri).map(|p| normalize_path(&p));
        let canonical_path = path.as_deref().and_then(|p| fs::canonicalize(p).ok());
        let line_index = LineIndex::new(&text);
        let headings = extract_headings(&text);
        Self {
            uri,
            path,
            canonical_path,
            text,
            line_index,
            headings,
        }
    }

    /// Replaces the document text and recomputes its line index and headings.
    pub fn update(&mut self, text: String) {
        self.line_index = LineIndex::new(&text);
        self.headings = extract_headings(&text);
        self.text = text;
    }
}

/// Converts a `file://` LSP URI to a local filesystem path.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let url = Url::parse(uri.as_str()).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    url.to_file_path().ok()
}

/// Converts an absolute filesystem path to a `file://` LSP URI.
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    let url = Url::from_file_path(path).ok()?;
    url.as_str().parse::<Uri>().ok()
}

/// Resolves `.` and `..` components lexically without dereferencing symlinks.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Resolves a Markdown link target to an LSP `Location`.
pub fn resolve_definition(
    current_doc: &OpenDocument,
    open_docs: &HashMap<String, OpenDocument>,
    workspace_roots: &[PathBuf],
    raw_target: &str,
    encoding: Encoding,
) -> Option<Location> {
    let trimmed = raw_target.trim().trim_start_matches('<').trim_end_matches('>');
    if trimmed.is_empty() {
        return None;
    }

    // Handle explicit `file://` URIs directly.
    if has_file_scheme(trimmed) {
        let url = Url::parse(trimmed).ok()?;
        let path = normalize_path(&url.to_file_path().ok()?);
        let fragment = url.fragment().map(str::to_string);
        let target_path = find_file_on_disk(&path)?;
        return resolve_in_target_file(
            &target_path,
            fragment.as_deref(),
            None,
            open_docs,
            encoding,
        );
    }

    // Ignore non-file external URLs such as `https://` or `mailto:`.
    if is_external_scheme(trimmed) {
        return None;
    }

    let (path_part, fragment) = match trimmed.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (trimmed, None),
    };

    // Same-document anchor link such as `#section-two`.
    if path_part.is_empty() {
        let range = match fragment {
            Some(frag) if !frag.is_empty() => resolve_fragment_in_text(
                &current_doc.text,
                &current_doc.line_index,
                &current_doc.headings,
                frag,
                true,
                encoding,
            )?,
            _ => Range::new(Position::new(0, 0), Position::new(0, 0)),
        };
        return Some(Location::new(current_doc.uri.clone(), range));
    }

    let current_path = current_doc.path.as_deref()?;
    let current_dir = current_path.parent()?;

    // Try percent-decoded path first, then the literal path.
    let decoded = percent_decode_str(path_part).decode_utf8_lossy().into_owned();
    let mut path_variants = Vec::with_capacity(2);
    path_variants.push(decoded.as_str());
    if decoded != path_part {
        path_variants.push(path_part);
    }

    for candidate_str in path_variants {
        // First try the path directly; if not found, try stripping a `:line[:col]` suffix.
        if let Some(target_path) =
            resolve_path_on_disk(candidate_str, current_path, current_dir, workspace_roots)
        {
            return resolve_in_target_file(&target_path, fragment, None, open_docs, encoding);
        }

        if let Some((stripped, line_col)) = split_line_col_suffix(candidate_str)
            && let Some(target_path) =
                resolve_path_on_disk(stripped, current_path, current_dir, workspace_roots)
        {
            return resolve_in_target_file(
                &target_path,
                fragment,
                Some(line_col),
                open_docs,
                encoding,
            );
        }
    }

    None
}

fn has_file_scheme(s: &str) -> bool {
    s.len() >= 7 && s[..7].eq_ignore_ascii_case("file://")
}

fn is_external_scheme(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    if scheme.is_empty() {
        return false;
    }
    let valid_scheme = scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-'));
    if !valid_scheme {
        return false;
    }
    if rest.starts_with("//") {
        return true;
    }
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "mailto" | "tel" | "data" | "javascript" | "urn" | "about" | "irc" | "ssh"
    )
}

fn split_line_col_suffix(s: &str) -> Option<(&str, (u32, Option<u32>))> {
    let (before_last, last) = s.rsplit_once(':')?;
    let last_num: u32 = last.parse().ok()?;
    if last_num == 0 {
        return None;
    }
    if let Some((path, mid)) = before_last.rsplit_once(':')
        && let Ok(line_num) = mid.parse::<u32>()
        && line_num > 0
    {
        return Some((path, (line_num, Some(last_num))));
    }
    Some((before_last, (last_num, None)))
}

fn resolve_path_on_disk(
    path_str: &str,
    current_path: &Path,
    current_dir: &Path,
    workspace_roots: &[PathBuf],
) -> Option<PathBuf> {
    let path_without_query = strip_query_if_needed(path_str);

    if let Some(rest) = path_without_query.strip_prefix("~/") {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let candidate = normalize_path(&home.join(rest));
        return find_file_on_disk(&candidate);
    }

    if path_without_query.starts_with('/') {
        // 1. Treat leading `/` as an absolute filesystem path first.
        let abs = normalize_path(Path::new(path_without_query));
        if let Some(found) = find_file_on_disk(&abs) {
            return Some(found);
        }

        // 2. Fall back to root-relative paths under workspace folders or the nearest `.git` root.
        let rel = path_without_query.trim_start_matches('/');
        for root in workspace_roots {
            let candidate = normalize_path(&root.join(rel));
            if let Some(found) = find_file_on_disk(&candidate) {
                return Some(found);
            }
        }
        if let Some(git_root) = find_git_root(current_path) {
            let candidate = normalize_path(&git_root.join(rel));
            if let Some(found) = find_file_on_disk(&candidate) {
                return Some(found);
            }
        }
        return None;
    }

    // Relative path resolved against the directory of the current document.
    let candidate = normalize_path(&current_dir.join(path_without_query));
    if let Some(found) = find_file_on_disk(&candidate) {
        return Some(found);
    }

    // Retry with literal `?` intact in case the filename actually contains `?`.
    if path_without_query != path_str {
        let literal = normalize_path(&current_dir.join(path_str));
        if let Some(found) = find_file_on_disk(&literal) {
            return Some(found);
        }
    }

    None
}

fn strip_query_if_needed(s: &str) -> &str {
    s.split_once('?').map(|(p, _)| p).unwrap_or(s)
}

fn find_git_root(start_file: &Path) -> Option<PathBuf> {
    let mut dir = start_file.parent()?;
    loop {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

fn find_file_on_disk(candidate: &Path) -> Option<PathBuf> {
    if candidate.is_file() {
        return Some(candidate.to_path_buf());
    }

    if candidate.is_dir() {
        for index in ["README.md", "readme.md", "index.md"] {
            let p = candidate.join(index);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    // Try appending `.md` or `.markdown` for extensionless links (e.g. wiki-links).
    let ext = candidate
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("md" | "markdown")) {
        for suffix in [".md", ".markdown"] {
            let mut os = candidate.as_os_str().to_os_string();
            os.push(suffix);
            let with_ext = PathBuf::from(os);
            if with_ext.is_file() {
                return Some(with_ext);
            }
        }
    }

    None
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdx" | "mkd" | "mdown"
            )
        })
}

fn find_open_doc<'a>(
    target_path: &Path,
    open_docs: &'a HashMap<String, OpenDocument>,
) -> Option<&'a OpenDocument> {
    if let Some(doc) = open_docs
        .values()
        .find(|doc| doc.path.as_deref() == Some(target_path))
    {
        return Some(doc);
    }
    let canonical = fs::canonicalize(target_path).ok()?;
    open_docs
        .values()
        .find(|doc| doc.canonical_path.as_deref() == Some(canonical.as_path()))
}

fn resolve_in_target_file(
    target_path: &Path,
    fragment: Option<&str>,
    line_col: Option<(u32, Option<u32>)>,
    open_docs: &HashMap<String, OpenDocument>,
    encoding: Encoding,
) -> Option<Location> {
    let open_doc = find_open_doc(target_path, open_docs);
    let target_uri = match open_doc {
        Some(doc) => doc.uri.clone(),
        None => path_to_uri(target_path)?,
    };

    if let Some(frag) = fragment
        && !frag.is_empty()
    {
        let is_md = open_doc.is_some() || is_markdown_path(target_path);
        let range = if let Some(doc) = open_doc {
            resolve_fragment_in_text(&doc.text, &doc.line_index, &doc.headings, frag, is_md, encoding)?
        } else {
            let text = fs::read_to_string(target_path).ok()?;
            let line_index = LineIndex::new(&text);
            let headings = if is_md {
                extract_headings(&text)
            } else {
                Vec::new()
            };
            resolve_fragment_in_text(&text, &line_index, &headings, frag, is_md, encoding)?
        };
        return Some(Location::new(target_uri, range));
    }

    if let Some((line, col)) = line_col {
        let zero_line = line.saturating_sub(1);
        let zero_col = col.unwrap_or(1).saturating_sub(1);
        let pos = Position::new(zero_line, zero_col);
        return Some(Location::new(target_uri, Range::new(pos, pos)));
    }

    let start = Position::new(0, 0);
    Some(Location::new(target_uri, Range::new(start, start)))
}

fn resolve_fragment_in_text(
    text: &str,
    line_index: &LineIndex,
    headings: &[Heading],
    fragment: &str,
    is_markdown: bool,
    encoding: Encoding,
) -> Option<Range> {
    if is_markdown && let Some(heading) = find_heading(headings, fragment) {
        return Some(line_index.byte_range_to_lsp(text, heading.heading_range.clone(), encoding));
    }

    if let Some((start_line, end_line)) = parse_line_fragment(fragment) {
        let max_line = line_index.line_count().saturating_sub(1) as u32;
        let s = start_line.saturating_sub(1).min(max_line);
        let e = end_line.unwrap_or(start_line).saturating_sub(1).min(max_line);
        return Some(Range::new(Position::new(s, 0), Position::new(e, 0)));
    }

    if is_markdown {
        None
    } else {
        let start = Position::new(0, 0);
        Some(Range::new(start, start))
    }
}

/// Parses GitHub-style line fragments such as `L42` or `L42-L50`.
fn parse_line_fragment(fragment: &str) -> Option<(u32, Option<u32>)> {
    let trimmed = fragment.trim_start_matches('#');
    let rest = trimmed.strip_prefix('L').or_else(|| trimmed.strip_prefix('l'))?;
    if let Some((a, b)) = rest.split_once('-') {
        let start: u32 = a.parse().ok()?;
        let b_num = b.strip_prefix('L').or_else(|| b.strip_prefix('l')).unwrap_or(b);
        let end: u32 = b_num.parse().ok()?;
        if start == 0 || end == 0 {
            return None;
        }
        Some((start, Some(end.max(start))))
    } else {
        let start: u32 = rest.parse().ok()?;
        if start == 0 {
            return None;
        }
        Some((start, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mdlsp-test-{name}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolves_relative_file_heading_and_code_line_links() {
        let dir = make_temp_dir("basic");
        let a_path = dir.join("a.md");
        let thing_path = dir.join("thing.md");
        let code_path = dir.join("main.rs");

        fs::write(&a_path, "# Top\n\n[thing](./thing.md)\n").unwrap();
        fs::write(&thing_path, "# Thing\n\n## Section Two\n\nHello\n").unwrap();
        fs::write(&code_path, "fn main() {\n    println!(\"hi\");\n}\n").unwrap();

        let a_uri = path_to_uri(&a_path).unwrap();
        let doc = OpenDocument::new(a_uri.clone(), fs::read_to_string(&a_path).unwrap());
        let mut open_docs = HashMap::new();
        open_docs.insert(a_uri.as_str().to_string(), doc.clone());

        let loc1 = resolve_definition(&doc, &open_docs, &[], "./thing.md", Encoding::Utf8).unwrap();
        assert_eq!(loc1.uri, path_to_uri(&thing_path).unwrap());
        assert_eq!(loc1.range.start, Position::new(0, 0));

        let loc2 =
            resolve_definition(&doc, &open_docs, &[], "./thing.md#section-two", Encoding::Utf8)
                .unwrap();
        assert_eq!(loc2.uri, path_to_uri(&thing_path).unwrap());
        assert_eq!(loc2.range.start, Position::new(2, 0));

        let loc3 = resolve_definition(&doc, &open_docs, &[], "#top", Encoding::Utf8).unwrap();
        assert_eq!(loc3.uri, a_uri);
        assert_eq!(loc3.range.start, Position::new(0, 0));

        let loc4 =
            resolve_definition(&doc, &open_docs, &[], "./main.rs#L2", Encoding::Utf8).unwrap();
        assert_eq!(loc4.uri, path_to_uri(&code_path).unwrap());
        assert_eq!(loc4.range.start, Position::new(1, 0));

        let loc5 =
            resolve_definition(&doc, &open_docs, &[], "main.rs:2:5", Encoding::Utf8).unwrap();
        assert_eq!(loc5.uri, path_to_uri(&code_path).unwrap());
        assert_eq!(loc5.range.start, Position::new(1, 4));

        // Extensionless link falls back to `.md`.
        let loc6 =
            resolve_definition(&doc, &open_docs, &[], "thing#section-two", Encoding::Utf8).unwrap();
        assert_eq!(loc6.uri, path_to_uri(&thing_path).unwrap());
        assert_eq!(loc6.range.start, Position::new(2, 0));

        // External links return None.
        assert!(
            resolve_definition(&doc, &open_docs, &[], "https://example.com", Encoding::Utf8)
                .is_none()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uses_unsaved_open_buffer_for_target_headings() {
        let dir = make_temp_dir("unsaved");
        let a_path = dir.join("a.md");
        let b_path = dir.join("b.md");
        fs::write(&a_path, "[b](./b.md#new-heading)\n").unwrap();
        fs::write(&b_path, "# Old Heading\n").unwrap();

        let a_uri = path_to_uri(&a_path).unwrap();
        let b_uri = path_to_uri(&b_path).unwrap();
        let a_doc = OpenDocument::new(a_uri.clone(), fs::read_to_string(&a_path).unwrap());
        let b_doc = OpenDocument::new(b_uri.clone(), "# Old Heading\n\n## New Heading\n".into());

        let mut open_docs = HashMap::new();
        open_docs.insert(a_uri.as_str().to_string(), a_doc.clone());
        open_docs.insert(b_uri.as_str().to_string(), b_doc);

        let loc =
            resolve_definition(&a_doc, &open_docs, &[], "./b.md#new-heading", Encoding::Utf8)
                .unwrap();
        assert_eq!(loc.uri, b_uri);
        assert_eq!(loc.range.start, Position::new(2, 0));

        let _ = fs::remove_dir_all(&dir);
    }
}

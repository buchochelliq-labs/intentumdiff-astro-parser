//! Astro component parser plugin — full-parse mode.
//!
//! Handles `.astro` single-file component files.
//!
//! Astro components have an optional *frontmatter* fence (`---`), which
//! contains TypeScript/JavaScript imports and server-side logic, followed by
//! an HTML/JSX-like template body.
//!
//! Semantic nodes produced:
//!   astro_component    — root; label = filename stem
//!   frontmatter_block  — code between opening and closing `---` fences
//!   template_body      — everything after the closing `---` fence

use intentumdiff_plugin_sdk::tree::{SemanticNode, SemanticNodeBuilder};

wit_bindgen::generate!({
    path: "wit/plugin.wit",
    world: "parser-plugin",
});

use crate::exports::intentdiff::plugin::parser::ExamplePair;
use crate::exports::intentdiff::plugin::parser::Guest;
use crate::exports::intentdiff::plugin::parser::LanguageInfoRecord;
use crate::exports::intentdiff::plugin::parser::ParserMode;

const PLUGIN_METADATA: &str = include_str!("../plugin_metadata.info");

fn language_info_for(ids: Vec<String>) -> Vec<LanguageInfoRecord> {
    let metadata = intentumdiff_plugin_sdk::metadata::parse_plugin_metadata(PLUGIN_METADATA);
    ids.into_iter()
        .map(|language_id| {
            let info = metadata.language_or_default(&language_id);
            LanguageInfoRecord {
                language_id: info.language_id,
                language_name: info.language_name,
                language_short_name: info.language_short_name,
                monaco_language: info.monaco_language,
                default_filename: info.default_filename,
                language_file_extensions: info.language_file_extensions,
                author: metadata.author().to_string(),
                plugin_version: metadata.plugin_version().to_string(),
                last_updated: metadata.last_updated().to_string(),
            }
        })
        .collect()
}
struct AstroParser;

// ---------------------------------------------------------------------------
// Content hash (djb2)
// ---------------------------------------------------------------------------

fn content_hash(s: &str) -> String {
    let mut h: u64 = 5381;
    for b in s.bytes() {
        h = h.wrapping_mul(33).wrapping_add(b as u64);
    }
    format!("{:016x}", h)
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

struct ParsedBlock {
    start_line: u32,
    end_line: u32,
    content_start_line: u32,
    content: String,
    hash: String,
}

struct ParsedAstro {
    frontmatter: Option<ParsedBlock>,
    template: Option<ParsedBlock>,
}

fn parse_astro(source: &str) -> ParsedAstro {
    let lines: Vec<&str> = source.lines().collect();
    let total = lines.len();

    // The frontmatter fence must start on line 0 (possibly after BOM or empty line).
    let first_nonempty = lines
        .iter()
        .enumerate()
        .find(|(_, l)| !l.trim().is_empty())
        .map(|(i, _)| i);

    let (fence_open, after_open) = if let Some(idx) = first_nonempty {
        if lines[idx].trim() == "---" {
            (Some(idx), idx + 1)
        } else {
            (None, 0)
        }
    } else {
        (None, 0)
    };

    if let Some(fence_open_line) = fence_open {
        // Find the closing `---`
        let fence_close = lines[after_open..]
            .iter()
            .enumerate()
            .find(|(_, l)| l.trim() == "---")
            .map(|(i, _)| after_open + i);

        if let Some(fence_close_line) = fence_close {
            let fm_content: String = lines[after_open..fence_close_line].join("\n");
            let fm_hash = content_hash(&fm_content);
            let template_start = fence_close_line + 1;
            let template_content: String = lines[template_start..].join("\n");
            let tpl_hash = content_hash(&template_content);
            return ParsedAstro {
                frontmatter: Some(ParsedBlock {
                    start_line: fence_open_line as u32,
                    end_line: fence_close_line as u32,
                    content_start_line: after_open as u32,
                    content: fm_content,
                    hash: fm_hash,
                }),
                template: if template_start < total {
                    Some(ParsedBlock {
                        start_line: template_start as u32,
                        end_line: (total - 1) as u32,
                        content_start_line: template_start as u32,
                        content: template_content,
                        hash: tpl_hash,
                    })
                } else {
                    None
                },
            };
        } else {
            // Unclosed frontmatter — treat entire file as frontmatter
            let fm_content = source.to_string();
            let fm_hash = content_hash(&fm_content);
            return ParsedAstro {
                frontmatter: Some(ParsedBlock {
                    start_line: fence_open_line as u32,
                    end_line: (total.saturating_sub(1)) as u32,
                    content_start_line: fence_open_line as u32,
                    content: fm_content,
                    hash: fm_hash,
                }),
                template: None,
            };
        }
    }

    // No frontmatter — entire file is template
    let tpl_hash = content_hash(source);
    ParsedAstro {
        frontmatter: None,
        template: if total > 0 {
            Some(ParsedBlock {
                start_line: 0,
                end_line: (total - 1) as u32,
                content_start_line: 0,
                content: source.to_string(),
                hash: tpl_hash,
            })
        } else {
            None
        },
    }
}

fn make_leaf(
    id: &str, node_type: &str, label: impl Into<String>, line: u32,
    start_col: u32, end_col: u32,
) -> SemanticNode {
    SemanticNodeBuilder::new(
        id, node_type, label.into(), line, start_col, line, end_col, "",
    ).build()
}

fn is_identifier_like(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '-')
}

fn normalize_statement(line: &str) -> String {
    line.trim()
        .trim_end_matches(',')
        .trim_end_matches(';')
        .trim()
        .to_string()
}

/// What follows *word* and the white space after it, when *line* starts with that word. The
/// amount of white space between two words of a statement does not matter.
fn after_word<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(word)?;
    let next = rest.trim_start();
    (next.len() < rest.len()).then_some(next)
}

fn declaration_name(line: &str) -> Option<&str> {
    for keyword in ["const", "let", "var"] {
        if let Some(rest) = after_word(line, keyword) {
            let name = rest
                .split(|c: char| c.is_whitespace() || c == '=' || c == ':' || c == ';')
                .next()
                .unwrap_or("");
            if is_identifier_like(name) {
                return Some(name);
            }
        }
    }
    None
}

/// Decode a complete JavaScript string literal (`'..'`, `".."`, or a
/// backtick template without substitutions) and re-emit it in one canonical
/// double-quoted JSON spelling. Returns `None` for anything that is not
/// exactly one literal (concatenations, substitutions, legacy octal escapes,
/// lone surrogates), so such expressions keep their raw source label.
fn canonical_js_string_literal(expr: &str) -> Option<String> {
    let quote = expr.chars().next()?;
    if !matches!(quote, '\'' | '"' | '`') || expr.len() < 2 || !expr.ends_with(quote) {
        return None;
    }
    let body = &expr[1..expr.len() - 1];
    if quote == '`' && body.contains("${") {
        return None;
    }
    let mut decoded = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == quote || (quote != '`' && (ch == '\n' || ch == '\r')) {
            return None;
        }
        if ch != '\\' {
            decoded.push(ch);
            continue;
        }
        let escape = chars.next()?;
        match escape {
            'n' => decoded.push('\n'),
            't' => decoded.push('\t'),
            'r' => decoded.push('\r'),
            'b' => decoded.push('\u{8}'),
            'f' => decoded.push('\u{c}'),
            'v' => decoded.push('\u{b}'),
            '0' if !chars.peek().is_some_and(|c| c.is_ascii_digit()) => decoded.push('\0'),
            '0'..='9' => return None,
            'x' => {
                let hex: String = (0..2).filter_map(|_| chars.next()).collect();
                if hex.len() != 2 {
                    return None;
                }
                decoded.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            'u' => {
                let code = if chars.peek() == Some(&'{') {
                    chars.next();
                    let mut hex = String::new();
                    loop {
                        match chars.next()? {
                            '}' => break,
                            c => hex.push(c),
                        }
                    }
                    if hex.is_empty() {
                        return None;
                    }
                    u32::from_str_radix(&hex, 16).ok()?
                } else {
                    let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                    if hex.len() != 4 {
                        return None;
                    }
                    u32::from_str_radix(&hex, 16).ok()?
                };
                // Surrogates (including split pairs) are left in raw form.
                decoded.push(char::from_u32(code)?);
            }
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => {}
            other => decoded.push(other),
        }
    }
    serde_json::to_string(&decoded).ok()
}

fn extract_frontmatter_children(
    content: &str,
    start_line: u32,
    id_prefix: &str,
) -> Vec<SemanticNode> {
    let mut children = Vec::new();
    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = normalize_statement(raw_line);
        if line.is_empty() {
            continue;
        }
        let absolute_line = start_line + line_idx as u32;
        // Semantic labels may be trimmed, but the span stays in ORIGINAL
        // source byte columns, including any indentation.
        let indentation = raw_line.len() - raw_line.trim_start().len();
        let child_id = format!("{}.{}", id_prefix, children.len());
        let node = if after_word(&line, "import").is_some() {
            Some(make_leaf(
                &child_id, "import_statement", collapse_layout_whitespace(&line, true), absolute_line,
                indentation as u32, (indentation + line.len()) as u32,
            ))
        } else {
            declaration_name(&line).map(|name| {
                // `line` begins with the keyword, and `name` is a slice of it.
                let name_start = indentation + (name.as_ptr() as usize - line.as_ptr() as usize);
                let mut decl = make_leaf(
                    &child_id, "variable_declaration", name.to_string(), absolute_line,
                    name_start as u32, (name_start + name.len()) as u32,
                );
                if let Some((lhs, rhs_raw)) = line.split_once('=') {
                    let rhs = rhs_raw.trim().trim_end_matches(';').trim();
                    if !rhs.is_empty() {
                        let rhs_start = indentation + lhs.len() + 1
                            + (rhs_raw.len() - rhs_raw.trim_start().len());
                        // The span stays on the original literal spelling; the
                        // label carries the decoded string value so that
                        // 'Ready' and "Ready" are the same semantic fact.
                        let value_label = canonical_js_string_literal(rhs)
                            .unwrap_or_else(|| collapse_layout_whitespace(rhs, true));
                        decl.children = vec![make_leaf(
                            &format!("{child_id}.0"), "declaration_value", value_label,
                            absolute_line, rhs_start as u32,
                            (rhs_start + rhs.len()) as u32,
                        )];
                    }
                }
                decl
            })
        };
        if let Some(node) = node {
            children.push(node);
        }
    }
    children
}

// Scan original UTF-8 source, not whitespace-separated fragments: Astro/JSX
// values can contain spaces, quotes and comparisons without creating attributes.
// A slash in a braced JSX expression may begin a JavaScript regex literal.
// In particular, /[/*]/ contains a comment-looking sequence inside a regex
// character class. Do not mistake it for /* ... */ and discard later tags.
// This is intentionally restricted to expression-start/operator contexts;
// ordinary HTML quoted values are never interpreted as JavaScript.
fn js_regex_literal_end(source: &str, slash: usize) -> Option<usize> {
    let prefix = source[..slash].trim_end();
    let previous = prefix.chars().last();
    // A slash after postfix ++/-- is division, not a regex opener. Both
    // attribute scanners share this classifier; treating it as regex can
    // consume a later closing tag and silently drop subsequent elements.
    if prefix.ends_with("++") || prefix.ends_with("--") {
        return None;
    }
    // An expression can also begin with a regex, or have one after `=>` or a
    // keyword: `/a  b/`, `x => /a  b/`, `return /a  b/`.
    let word = prefix.rsplit(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))).next();
    let after_keyword = matches!(word, Some("return" | "typeof" | "case" | "in" | "of" | "delete" | "void" | "throw" | "await" | "yield" | "else" | "do" | "instanceof"));
    if !after_keyword && !prefix.ends_with("=>")
        && !matches!(previous, None | Some('{' | '(' | '[' | '=' | ':' | ',' | ';' | '?' | '!' | '&' | '|' | '+' | '-' | '*' | '%' | '^' | '~')) {
        return None;
    }
    let mut escaped = false;
    let mut in_class = false;
    for (relative, ch) in source[slash + 1..].char_indices() {
        let at = slash + 1 + relative;
        if ch == '\n' {
            return None;
        }
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => return Some(at + 1),
            _ => {}
        }
    }
    None
}

fn attribute_token_ranges(attrs: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = None;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut braces = 0_usize;
    let mut js_block_comment = false;
    let mut js_line_comment = false;
    let mut skip_before_byte = 0_usize;

    for (idx, ch) in attrs.char_indices() {
        if idx < skip_before_byte {
            continue;
        }
        if js_block_comment {
            if ch == '*' && attrs[idx + 1..].starts_with('/') {
                js_block_comment = false;
                skip_before_byte = idx + 2;
            }
            continue;
        }
        if js_line_comment {
            if ch != '\n' {
                continue;
            }
            js_line_comment = false;
        }
        if ch.is_whitespace() && quote.is_none() && braces == 0 {
            if let Some(begin) = start.take() {
                ranges.push((begin, idx));
            }
            continue;
        }
        if start.is_none() {
            start = Some(idx);
        }
        if let Some(active_quote) = quote {
            // HTML quoted attributes use literal backslashes. Only JS strings
            // inside braced Astro/JSX expressions have backslash escaping.
            if braces > 0 && escaped {
                escaped = false;
            } else if braces > 0 && ch == '\\' {
                escaped = true;
            } else if ch == active_quote {
                quote = None;
            }
            continue;
        }
        // JS comments inside braced expressions must not change quote or
        // brace depth. The two lexical scanners use the same boundary rule.
        if braces > 0 && ch == '/' {
            if attrs[idx + 1..].starts_with('*') {
                js_block_comment = true;
                skip_before_byte = idx + 2;
                continue;
            }
            if attrs[idx + 1..].starts_with('/') {
                js_line_comment = true;
                skip_before_byte = idx + 2;
                continue;
            }
            if let Some(end) = js_regex_literal_end(attrs, idx) {
                skip_before_byte = end;
                continue;
            }
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '`' if braces > 0 => quote = Some(ch),
            '{' => braces += 1,
            '}' if braces > 0 => braces -= 1,
            _ => {}
        }
    }
    if let Some(begin) = start {
        ranges.push((begin, attrs.len()));
    }
    ranges
}

fn parse_attr_labels(attrs: &str) -> Vec<(String, usize, usize)> {
    attribute_token_ranges(attrs)
        .into_iter()
        .filter_map(|(start, end)| {
            let part = &attrs[start..end];
            let clean = part.trim().trim_end_matches('>').trim_end_matches('/').trim();
            if clean.is_empty() {
                return None;
            }
            let (name, value) = clean.split_once('=').unwrap_or((clean, ""));
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            let label = if value.is_empty() {
                name.to_string()
            } else if value.trim().starts_with('{') {
                // A braced value is a JS/JSX expression: its layout (e.g. a
                // value spread over several lines) is not semantic (#23).
                let value = value.trim().trim_matches('{').trim_matches('}');
                format!("{}={}", name, collapse_layout_whitespace(value, true))
            } else {
                let value = value.trim().trim_matches('"').trim_matches('\'')
                    .trim_matches('{').trim_matches('}');
                format!("{}={}", name, value)
            };
            Some((label, start, end))
        })
        .collect()
}

fn parse_tag_segment(segment: &str) -> Option<(String, String)> {
    let trimmed = segment.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('!') {
        return None;
    }
    let tag_end = trimmed
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(trimmed.len());
    let tag = trimmed[..tag_end].trim();
    if tag.is_empty() {
        return None;
    }
    let attrs = trimmed[tag_end..]
        .trim()
        .trim_end_matches('/')
        .trim()
        .to_string();
    Some((tag.to_lowercase(), attrs))
}

// Return a source-byte position only for the matching expression brace.
// Treat JS strings, block/line comments and regex character classes as
// lexical bodies: a '}' in one is not the end of an Astro interpolation.
fn balanced_interpolation_end(line: &str, opening: usize) -> Option<usize> {
    let mut depth = 1_usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut block_comment = false;
    let mut skip_before_byte = 0_usize;

    for (relative, ch) in line[opening + 1..].char_indices() {
        let at = opening + 1 + relative;
        if at < skip_before_byte {
            continue;
        }
        if block_comment {
            if ch == '*' && line[at + 1..].starts_with('/') {
                block_comment = false;
                skip_before_byte = at + 2;
            }
            continue;
        }
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        if ch == '/' {
            if line[at + 1..].starts_with('*') {
                block_comment = true;
                skip_before_byte = at + 2;
                continue;
            }
            if line[at + 1..].starts_with('/') {
                // Line comment: the closing brace can only follow a line
                // break (a multi-line expression joined across lines, #23).
                match line[at..].find('\n') {
                    Some(newline) => {
                        skip_before_byte = at + newline;
                        continue;
                    }
                    None => return None,
                }
            }
            if let Some(end) = js_regex_literal_end(line, at) {
                skip_before_byte = end;
                continue;
            }
        }
        match ch {
            '"' | '\'' | '\u{60}' => quote = Some(ch),
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The layout-independent spelling of a braced JS/JSX expression (`js`) or of
/// a raw-text CSS body: every whitespace run outside a string literal, comment
/// or regex literal becomes one space, and the ends are trimmed, as HTML text
/// is collapsed (#21). A run ending a JS line comment stays a line break, so
/// code after the comment is not mistaken for comment text. Whitespace inside
/// literals and comments is kept verbatim.
fn collapse_layout_whitespace(source: &str, js: bool) -> String {
    let mut out = String::with_capacity(source.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut line_comment = false;
    let mut pending_space = false;
    let mut pending_newline = false;
    let mut skip_before_byte = 0_usize;
    for (idx, ch) in source.char_indices() {
        if idx < skip_before_byte {
            continue;
        }
        if let Some(active) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        if line_comment {
            if ch == '\n' {
                line_comment = false;
                out.truncate(out.trim_end().len());
                pending_newline = true;
            } else {
                out.push(ch);
            }
            continue;
        }
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if !out.is_empty() {
            if pending_newline {
                out.push('\n');
            } else if pending_space {
                out.push(' ');
            }
        }
        pending_space = false;
        pending_newline = false;
        if ch == '/' && source[idx + 1..].starts_with('*') {
            let end = source[idx + 2..].find("*/").map_or(source.len(), |e| idx + 2 + e + 2);
            out.push_str(&source[idx..end]);
            skip_before_byte = end;
            continue;
        }
        if js && ch == '/' {
            if source[idx + 1..].starts_with('/') {
                line_comment = true;
                out.push(ch);
                continue;
            }
            if let Some(end) = js_regex_literal_end(source, idx) {
                out.push_str(&source[idx..end]);
                skip_before_byte = end;
                continue;
            }
        }
        if matches!(ch, '"' | '\'') || (js && ch == '`') {
            quote = Some(ch);
        }
        out.push(ch);
    }
    out
}

fn extract_brace_labels(line: &str) -> Vec<(String, usize, usize)> {
    let mut labels = Vec::new();
    let mut cursor = 0;
    while let Some(relative_start) = line[cursor..].find('{') {
        let opening = cursor + relative_start;
        if line[opening..].starts_with("{{") {
            cursor = opening + 2;
            continue;
        }
        if let Some(close) = balanced_interpolation_end(line, opening) {
            let raw_label = &line[opening + 1..close];
            let expression = raw_label.trim();
            // Leading /* comments and /regex/ are valid JS expression evidence.
            // They must not be discarded as template-control closers.
            if !expression.is_empty() && !expression.starts_with('#') {
                // The span covers the original source expression; the label
                // is its layout-independent spelling (#23).
                let start = opening + 1 + raw_label.len() - raw_label.trim_start().len();
                labels.push((
                    collapse_layout_whitespace(expression, true),
                    start,
                    start + expression.len(),
                ));
            }
            cursor = close + 1;
        } else {
            break;
        }
    }
    labels
}

 // '>' ends a tag only outside quoted/JSX attribute values. All offsets are
 // byte offsets from char_indices so multibyte UTF-8 prefixes stay anchored.
fn find_tag_close(after_open: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut braces = 0_usize;
    let mut js_block_comment = false;
    let mut js_line_comment = false;
    let mut skip_before_byte = 0_usize;
    for (idx, ch) in after_open.char_indices() {
        if idx < skip_before_byte {
            continue;
        }
        if js_block_comment {
            if ch == '*' && after_open[idx + 1..].starts_with('/') {
                js_block_comment = false;
                skip_before_byte = idx + 2;
            }
            continue;
        }
        if js_line_comment {
            if ch != '\n' {
                continue;
            }
            js_line_comment = false;
        }
        if let Some(active_quote) = quote {
            // HTML quoted attributes use literal backslashes. Only JS strings
            // inside braced Astro/JSX expressions have backslash escaping.
            if braces > 0 && escaped {
                escaped = false;
            } else if braces > 0 && ch == '\\' {
                escaped = true;
            } else if ch == active_quote {
                quote = None;
            }
            continue;
        }
        // JS comments inside braced expressions must not change quote or
        // brace depth. The two lexical scanners use the same boundary rule.
        if braces > 0 && ch == '/' {
            if after_open[idx + 1..].starts_with('*') {
                js_block_comment = true;
                skip_before_byte = idx + 2;
                continue;
            }
            if after_open[idx + 1..].starts_with('/') {
                js_line_comment = true;
                skip_before_byte = idx + 2;
                continue;
            }
            if let Some(end) = js_regex_literal_end(after_open, idx) {
                skip_before_byte = end;
                continue;
            }
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '`' if braces > 0 => quote = Some(ch),
            '{' => braces += 1,
            '}' if braces > 0 => braces -= 1,
            '>' if braces == 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

// Raw-text HTML elements do not interpret "<!--" inside script/style source.
// Match only a real closing tag boundary, preserving original UTF-8 byte offsets.
fn find_raw_text_close(rest: &str, tag: &str) -> Option<usize> {
    let mut cursor = 0;
    while let Some(relative) = rest[cursor..].find("</") {
        let at = cursor + relative;
        let remaining = &rest[at + 2..];
        if remaining.get(..tag.len()).is_some_and(|name| name.eq_ignore_ascii_case(tag))
            && remaining[tag.len()..].chars().next().is_some_and(
                |ch| ch.is_whitespace() || ch == '>' || ch == '/'
            )
        {
            return Some(at);
        }
        cursor = at + 2;
    }
    None
}

// Astro expressions can contain actual JSX elements, e.g.
// {items.map(item => <p id="inside">{item}</p>)}. A '<' in a JS
// string/comment/regex or a comparison must not fabricate template markup.
fn looks_like_nested_jsx_tag(source: &str, at: usize) -> bool {
    let tail = source[at + 1..].strip_prefix('/').unwrap_or(&source[at + 1..]);
    if !tail.chars().next().is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_') {
        return false;
    }
    let prefix = source[..at].trim_end();
    matches!(prefix.chars().last(),
        None | Some('{' | '(' | '[' | '=' | '>' | ':' | ',' | '?'))
        || prefix.ends_with("return")
}

// Find HTML/JSX markup while respecting JavaScript lexical bodies inside
// Astro interpolations. Offsets are original UTF-8 bytes, not rendered text.
fn next_html_open(rest: &str) -> Option<usize> {
    let mut braces = 0_usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut block_comment = false;
    let mut line_comment = false;
    let mut skip_before_byte = 0_usize;
    for (idx, ch) in rest.char_indices() {
        if idx < skip_before_byte {
            continue;
        }
        if block_comment {
            if ch == '*' && rest[idx + 1..].starts_with('/') {
                block_comment = false;
                skip_before_byte = idx + 2;
            }
            continue;
        }
        if line_comment {
            if ch == '\n' {
                line_comment = false;
            } else {
                continue;
            }
        }
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        if braces > 0 && ch == '/' {
            if rest[idx + 1..].starts_with('*') {
                block_comment = true;
                skip_before_byte = idx + 2;
                continue;
            }
            if rest[idx + 1..].starts_with('/') {
                line_comment = true;
                skip_before_byte = idx + 2;
                continue;
            }
            if let Some(end) = js_regex_literal_end(rest, idx) {
                skip_before_byte = end;
                continue;
            }
        }
        if braces > 0 {
            match ch {
                '{' => braces += 1,
                '}' => braces -= 1,
                '"' | '\'' | '`' => quote = Some(ch),
                '<' if looks_like_nested_jsx_tag(rest, idx) => return Some(idx),
                _ => {}
            }
            continue;
        }
        match ch {
            '{' => braces = 1,
            '<' => return Some(idx),
            _ => {}
        }
    }
    None
}

fn extract_template_children(content: &str, start_line: u32, id_prefix: &str) -> Vec<SemanticNode> {
    let mut children = Vec::new();
    let mut in_html_comment = false;
    // The open <script>/<style> element whose raw-text body is being read.
    let mut raw_text: Option<RawText> = None;
    // An opening tag whose `>` is on a later line (multi-line attributes).
    let mut pending_tag: Option<PendingTag> = None;
    // The last emitted text fact if it ran to the end of its line, so a run
    // continuing at the start of the next line collapses into it (#21).
    let mut open_text: Option<OpenText> = None;
    // Interpolations of a multi-line opening tag, emitted after its element.
    let mut deferred_interpolations: Vec<Interpolation> = Vec::new();
    for (line_idx, line) in content.lines().enumerate() {
        let absolute_line = start_line + line_idx as u32;
        let mut rest = line;
        // Mask only non-interpolation comment/raw-text bytes, preserving exact
        // UTF-8 byte columns of all remaining source tokens.
        let mut interpolation_visible = line.as_bytes().to_vec();
        // Byte ranges of tag markup on this line (never static text).
        let mut markup_ranges: Vec<(usize, usize)> = Vec::new();
        // Byte ranges of this line inside a multi-line opening tag. Their
        // interpolations come from the joined tag source instead, so an
        // expression spanning lines is one complete fact (#23).
        let mut joined_tag_ranges: Vec<(usize, usize)> = Vec::new();
        if let Some(pending) = &mut pending_tag {
            // Close the tag on the joined source so quote/brace state carries
            // across lines; the `>` can only lie on this newly added line.
            pending.text.push('\n');
            let line_offset = pending.text.len();
            pending.text.push_str(line);
            pending.lines.push((line_offset, absolute_line));
            if let Some(close) = find_tag_close(&pending.text) {
                let close_col = close - line_offset;
                markup_ranges.push((0, close_col + 1));
                joined_tag_ranges.push((0, close_col + 1));
                rest = &line[close_col + 1..];
                let mut pending = pending_tag.take().expect("pending tag");
                deferred_interpolations.append(&mut pending.interpolations);
                deferred_interpolations.extend(pending.tag_interpolations(close));
                let at = |offset: usize| pending.position(offset);
                let child_id = format!("{}.{}", id_prefix, children.len());
                if let Some((element, raw_name)) = open_tag_element(
                    &child_id, &pending.text[..close], (pending.lines[0].1, pending.open_col), &at,
                ) {
                    children.push(element);
                    if let Some(tag) = raw_name {
                        raw_text = Some(RawText::new(tag));
                    }
                }
            } else {
                markup_ranges.push((0, line.len()));
                joined_tag_ranges.push((0, line.len()));
                rest = "";
            }
        }
        loop {
            // The contents of <script>/<style> are not HTML markup. In
            // particular, a JS/CSS string containing "<!--" cannot open an
            // HTML comment that consumes subsequent semantic elements.
            // Their source is one raw-text fact, not template facts (#24).
            if let Some(raw) = &mut raw_text {
                let offset = line.len() - rest.len();
                if let Some(close) = find_raw_text_close(rest, &raw.tag) {
                    interpolation_visible[offset..offset + close].fill(b' ');
                    raw.push(line, absolute_line, offset, offset + close);
                    let child_id = format!("{}.{}", id_prefix, children.len());
                    children.extend(raw_text.take().and_then(|raw| raw.into_node(&child_id)));
                    rest = &rest[close..];
                } else {
                    interpolation_visible[offset..].fill(b' ');
                    raw.push(line, absolute_line, offset, line.len());
                    break;
                }
            }
            // HTML comments are not tags or interpolations. Skip their bytes
            // before quote/brace tracking, even across multiple lines.
            if in_html_comment {
                let offset = line.len() - rest.len();
                if let Some(end) = rest.find("-->") {
                    interpolation_visible[offset..offset + end + 3].fill(b' ');
                    rest = &rest[end + 3..];
                    in_html_comment = false;
                } else {
                    interpolation_visible[offset..].fill(b' ');
                    break;
                }
            }
            let Some(open_idx) = next_html_open(rest) else { break };
            let after_open = &rest[open_idx + 1..];
            let open_abs = line.len() - rest.len() + open_idx;
            // Markup opens at `<` followed by a tag name, `/` or `!` (leading
            // whitespace before the name is tolerated, as before); any other
            // `<` (e.g. `a <= b`) is ordinary text content.
            if !after_open.trim_start()
                .starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!')
            {
                rest = after_open;
                continue;
            }
            if after_open.starts_with("!--") {
                let start = line.len() - rest.len() + open_idx;
                interpolation_visible[start..start + 4].fill(b' ');
                in_html_comment = true;
                rest = &after_open[3..];
                continue;
            }
            if let Some(close_idx) = find_tag_close(after_open) {
                let segment = &after_open[..close_idx];
                // Account for already-consumed tags and UTF-8 prefixes.
                let segment_offset = line.len() - rest.len() + open_idx + 1;
                let at = |offset: usize| (absolute_line, (segment_offset + offset) as u32);
                let child_id = format!("{}.{}", id_prefix, children.len());
                if let Some((element, raw_name)) =
                    open_tag_element(&child_id, segment, (absolute_line, at(0).1 - 1), &at)
                {
                    children.push(element);
                    if let Some(tag) = raw_name {
                        raw_text = Some(RawText::new(tag));
                    }
                }
                markup_ranges.push((open_abs, open_abs + 1 + close_idx + 1));
                rest = &after_open[close_idx + 1..];
            } else {
                // Only a `<name` directly followed by its name begins an
                // opening tag that may continue on the next line; `a < b`
                // stays text.
                if after_open.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    markup_ranges.push((open_abs, line.len()));
                    joined_tag_ranges.push((open_abs, line.len()));
                    pending_tag = Some(PendingTag {
                        text: after_open.to_string(),
                        lines: vec![(0, absolute_line)],
                        first_col: open_abs + 1,
                        open_col: open_abs as u32,
                        interpolations: Vec::new(),
                    });
                }
                break;
            }
        }
        let visible = std::str::from_utf8(&interpolation_visible)
            .expect("masking complete UTF-8 source ranges preserves encoding");
        let mut scanned = visible.as_bytes().to_vec();
        for &(start, end) in &joined_tag_ranges {
            scanned[start..end].fill(b' ');
        }
        let scanned = std::str::from_utf8(&scanned)
            .expect("blanking whole tag ranges preserves encoding");
        let mut interpolations: Vec<Interpolation> = extract_brace_labels(scanned)
            .into_iter()
            .map(|(label, start, end)| {
                (label, (absolute_line, start as u32), (absolute_line, end as u32))
            })
            .collect();
        if let Some(pending) = &mut pending_tag {
            // Emit them after the tag's element once it closes, in the same
            // order as the single-line form (elements first, then
            // interpolations).
            pending.interpolations.append(&mut interpolations);
        } else {
            interpolations.splice(0..0, deferred_interpolations.drain(..));
        }
        for interpolation in interpolations {
            let child_id = format!("{}.{}", id_prefix, children.len());
            children.push(interpolation_node(&child_id, interpolation));
        }
        let (runs, line_is_blank_text) = static_text_runs(line, visible, &markup_ranges);
        if runs.is_empty() && !line_is_blank_text {
            open_text = None;
        }
        let run_count = runs.len();
        for (i, run) in runs.into_iter().enumerate() {
            let continues = open_text.take().filter(|_| i == 0 && run.at_line_start);
            let (index, label, start) = match continues {
                Some(prev) => (prev.index, format!("{} {}", prev.label, run.label), prev.start),
                None => (children.len(), run.label, (absolute_line, run.start as u32)),
            };
            let node = SemanticNodeBuilder::new(
                format!("{}.{}", id_prefix, index), "text", label.clone(),
                start.0, start.1, absolute_line, run.end as u32, "",
            ).build();
            if index == children.len() {
                children.push(node);
            } else {
                children[index] = node;
            }
            if i + 1 == run_count && run.at_line_end {
                open_text = Some(OpenText { index, label, start });
            }
        }
    }
    // An opening tag left unterminated at end of input keeps its
    // interpolation facts (as before multi-line tags were tracked).
    if let Some(mut pending) = pending_tag {
        let tag_interpolations = pending.tag_interpolations(pending.text.len());
        pending.interpolations.extend(tag_interpolations);
        for interpolation in pending.interpolations {
            let child_id = format!("{}.{}", id_prefix, children.len());
            children.push(interpolation_node(&child_id, interpolation));
        }
    }
    // A raw-text body left unterminated at end of input is still source.
    if let Some(raw) = raw_text {
        let child_id = format!("{}.{}", id_prefix, children.len());
        children.extend(raw.into_node(&child_id));
    }
    children
}

/// An interpolation fact: label, source start and end (line, byte column).
type Interpolation = (String, (u32, u32), (u32, u32));

fn interpolation_node(child_id: &str, (label, start, end): Interpolation) -> SemanticNode {
    SemanticNodeBuilder::new(
        child_id, "interpolation", label, start.0, start.1, end.0, end.1, "",
    ).build()
}

/// The source body of an open native `<script>`/`<style>` element, gathered
/// across lines until its closing tag (#24).
struct RawText {
    tag: String,
    body: String,
    /// Source (line, column) of the first and past the last non-blank byte.
    start: Option<(u32, u32)>,
    end: (u32, u32),
    started: bool,
}

impl RawText {
    fn new(tag: String) -> Self {
        RawText { tag, body: String::new(), start: None, end: (0, 0), started: false }
    }

    /// Add `line[from..to]`, the part of a source line inside the body.
    fn push(&mut self, line: &str, line_no: u32, from: usize, to: usize) {
        let segment = &line[from..to];
        if self.started {
            self.body.push('\n');
        }
        self.started = true;
        self.body.push_str(segment);
        let trimmed = segment.trim();
        if !trimmed.is_empty() {
            let leading = segment.len() - segment.trim_start().len();
            self.start.get_or_insert((line_no, (from + leading) as u32));
            self.end = (line_no, (from + segment.trim_end().len()) as u32);
        }
    }

    /// The `raw_text` fact: the body's layout-independent JS/CSS spelling,
    /// spanning its non-blank source. An empty body has no fact.
    fn into_node(self, child_id: &str) -> Option<SemanticNode> {
        let start = self.start?;
        let label = collapse_layout_whitespace(&self.body, self.tag == "script");
        Some(SemanticNodeBuilder::new(
            child_id, "raw_text", label, start.0, start.1, self.end.0, self.end.1, "",
        ).build())
    }
}

/// An opening tag whose closing `>` has not been seen yet: the source after
/// its `<`, joined with `\n` across lines, and where each line starts in it.
struct PendingTag {
    text: String,
    /// (byte offset in `text`, absolute source line) per joined line.
    lines: Vec<(usize, u32)>,
    /// Source column of `text[0]` on the first line.
    first_col: usize,
    open_col: u32,
    /// Interpolations seen before the tag on its first line.
    interpolations: Vec<Interpolation>,
}

impl PendingTag {
    /// Source (line, UTF-8 byte column) of a byte offset in `text`.
    fn position(&self, offset: usize) -> (u32, u32) {
        let idx = self.lines.partition_point(|&(start, _)| start <= offset) - 1;
        let (start, line) = self.lines[idx];
        let base = if idx == 0 { self.first_col } else { 0 };
        (line, (base + offset - start) as u32)
    }

    /// Interpolations inside the tag source `text[..end]`, scanned on the
    /// joined lines so an expression spanning lines is one fact (#23).
    fn tag_interpolations(&self, end: usize) -> Vec<Interpolation> {
        extract_brace_labels(&self.text[..end])
            .into_iter()
            .map(|(label, start, end)| (label, self.position(start), self.position(end)))
            .collect()
    }
}

/// A text fact that ran to the end of its source line.
struct OpenText {
    index: usize,
    label: String,
    start: (u32, u32),
}

/// The element node for one opening tag. `segment` is the source between `<`
/// and `>`; `at` maps a byte offset in it to its source (line, column). Also
/// returns the raw-text tag name when the tag opens `<script>`/`<style>` source.
fn open_tag_element(
    child_id: &str,
    segment: &str,
    open: (u32, u32),
    at: &dyn Fn(usize) -> (u32, u32),
) -> Option<(SemanticNode, Option<String>)> {
    let (tag, attrs) = parse_tag_segment(segment)?;
    // parse_tag_segment trims leading whitespace; retain its
    // original UTF-8 byte offset before locating attributes.
    let segment_prefix = segment.len() - segment.trim_start().len();
    let trimmed_segment = &segment[segment_prefix..];
    let tag_end = trimmed_segment
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(trimmed_segment.len());
    let raw_attrs = &trimmed_segment[tag_end..];
    let attrs_offset = segment_prefix + tag_end + raw_attrs.len() - raw_attrs.trim_start().len();
    let attr_children: Vec<SemanticNode> = parse_attr_labels(&attrs)
        .into_iter()
        .enumerate()
        .map(|(i, (label, start, end))| {
            let (start_line, start_col) = at(attrs_offset + start);
            let (end_line, end_col) = at(attrs_offset + end);
            SemanticNodeBuilder::new(
                format!("{}.{}", child_id, i), "attribute", label,
                start_line, start_col, end_line, end_col, "",
            )
            .build()
        })
        .collect();
    // Native HTML raw-text tags are lowercase. Astro imports
    // such as <Script> and <Style> are components with slots;
    // their original source case must survive classification.
    let source_tag = trimmed_segment[..tag_end].trim();
    let is_raw_text = matches!(source_tag, "script" | "style") && !segment.trim_end().ends_with('/');
    let (end_line, close_col) = at(segment.len());
    let element = SemanticNodeBuilder::new(
        child_id, "element", tag, open.0, open.1, end_line, close_col + 1, "",
    )
    .children(attr_children)
    .build();
    Some((element, is_raw_text.then(|| source_tag.to_string())))
}

// Static template text is emitted HTML content, so it is semantic. Text is
// every byte that is not tag markup, an HTML comment, raw-text script/style
// source or an `{...}` interpolation. Runs are split at markup boundaries and
// labelled with HTML-collapsed whitespace; spans are original UTF-8 bytes of
// the trimmed run.
fn static_text_runs(
    line: &str,
    visible: &str,
    markup_ranges: &[(usize, usize)],
) -> (Vec<TextRun>, bool) {
    let source = line.as_bytes();
    let mut is_text: Vec<bool> = source
        .iter()
        .zip(visible.as_bytes())
        .map(|(original, shown)| original == shown)
        .collect();
    for &(start, end) in markup_ranges {
        is_text[start..end.min(line.len())].fill(false);
    }
    let mut cursor = 0;
    while let Some(relative) = visible[cursor..].find('{') {
        let opening = cursor + relative;
        if !is_text[opening] {
            cursor = opening + 1;
            continue;
        }
        match balanced_interpolation_end(visible, opening) {
            Some(close) => {
                is_text[opening..=close].fill(false);
                cursor = close + 1;
            }
            None => {
                // Unterminated expression: its remainder is JS, not text.
                is_text[opening..].fill(false);
                break;
            }
        }
    }
    let blank = is_text.iter().all(|&t| t) && line.trim().is_empty();
    let mut runs = Vec::new();
    let mut idx = 0;
    while idx < line.len() {
        if !is_text[idx] {
            idx += 1;
            continue;
        }
        let begin = idx;
        while idx < line.len() && is_text[idx] {
            idx += 1;
        }
        let run = &line[begin..idx];
        let trimmed = run.trim();
        if trimmed.is_empty() {
            continue;
        }
        let start = begin + (run.len() - run.trim_start().len());
        let label = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        runs.push(TextRun {
            label,
            start,
            end: start + trimmed.len(),
            at_line_start: begin == 0,
            at_line_end: idx == line.len(),
        });
    }
    (runs, blank)
}

/// One static text run of a line; `at_line_start`/`at_line_end` say whether
/// only (whitespace) text separates it from the line's start/end.
struct TextRun {
    label: String,
    start: usize,
    end: usize,
    at_line_start: bool,
    at_line_end: bool,
}


fn process_impl(source: &str, filename: &str) -> String {
    let stem = filename
        .rsplit(['/', '\\'])
        .next()
        .and_then(|f| f.rsplit('.').nth(1))
        .unwrap_or("component");

    let parsed = parse_astro(source);
    let end_line = source.lines().count().saturating_sub(1) as u32;

    let mut children: Vec<SemanticNode> = Vec::new();
    let mut hashes: Vec<String> = Vec::new();

    if let Some(block) = &parsed.frontmatter {
        hashes.push(block.hash.clone());
        let id = format!("0.{}", children.len());
        let block_children =
            extract_frontmatter_children(&block.content, block.content_start_line, &id);
        children.push(
            SemanticNodeBuilder::new(
                &id,
                "frontmatter_block",
                "frontmatter",
                block.start_line,
                0,
                block.end_line,
                0,
                block.hash.clone(),
            )
            .children(block_children)
            .build(),
        );
    }

    if let Some(block) = &parsed.template {
        hashes.push(block.hash.clone());
        let id = format!("0.{}", children.len());
        let block_children =
            extract_template_children(&block.content, block.content_start_line, &id);
        children.push(
            SemanticNodeBuilder::new(
                &id,
                "template_body",
                "template",
                block.start_line,
                0,
                block.end_line,
                0,
                block.hash.clone(),
            )
            .children(block_children)
            .build(),
        );
    }

    let root_hash = content_hash(&hashes.join("|"));

    let root = SemanticNodeBuilder::new(
        "0",
        "astro_component",
        stem.to_string(),
        0,
        0,
        end_line,
        0,
        root_hash,
    )
    .children(children)
    .build();

    match serde_json::to_string(&root) {
        Ok(s) => s,
        Err(e) => format!(r#"{{"error":"Serialisation error: {}"}}"#, e),
    }
}

impl Guest for AstroParser {
    fn get_parser_mode() -> ParserMode {
        ParserMode::FullParse
    }
    fn grammar_id() -> String {
        "astro".to_string()
    }
    fn detect_language(filename: String, _content: String) -> String {
        if filename.to_lowercase().ends_with(".astro") {
            return "astro".to_string();
        }
        String::new()
    }
    fn preprocess_source(source: String) -> String {
        source
    }
    fn example(_language: String) -> ExamplePair {
        ExamplePair {
            old: "---\nconst title = \"My Site\";\n---\n<html>\n  <head><title>{title}</title></head>\n  <body>\n    <h1>Hello World</h1>\n    <p>Welcome to my site.</p>\n  </body>\n</html>\n".to_string(),
            new: "---\nconst title = \"My Site\";\nconst year = new Date().getFullYear();\n---\n<html lang=\"en\">\n  <head>\n    <meta charset=\"UTF-8\" />\n    <title>{title}</title>\n  </head>\n  <body>\n    <header><h1>Hello World</h1></header>\n    <main><p>Welcome to my site. &copy; {year}</p></main>\n  </body>\n</html>\n".to_string(),
        }
    }
    fn process(input: String, _language: String, filename: String) -> String {
        process_impl(&input, &filename)
    }
    fn trivia_node_types() -> Vec<String> {
        vec![]
    }
    fn language_ids() -> Vec<String> {
        vec!["astro".to_string()]
    }
    fn language_info() -> Vec<LanguageInfoRecord> {
        language_info_for(Self::language_ids())
    }
    fn priority() -> i32 {
        0
    }
}

export!(AstroParser);

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn compliance_process(source: &str) -> String {
        AstroParser::process(source.to_string(), "astro".to_string(), String::new())
    }

    fn compliance_detect(filename: &str, content: &str) -> String {
        AstroParser::detect_language(filename.to_string(), content.to_string())
    }

    intentumdiff_plugin_sdk::plugin_compliance_tests! {
        process: compliance_process,
        detect_fn: compliance_detect,
        detect_cases: [
            ("Page.astro", "", "astro"),
            ("notes.unrecognised-extension", "", ""),
        ],
        grammar_id: "astro",
        language_ids: ["astro"],
        samples: [
            &AstroParser::example("astro".to_string()).old,
            &AstroParser::example("astro".to_string()).new,
        ],
        exported_grammar_id: AstroParser::grammar_id,
        exported_language_ids: AstroParser::language_ids,
    }
    use crate::exports::intentdiff::plugin::parser::Guest;

    #[test]
    fn grammar_id_nonempty() {
        assert!(!AstroParser::grammar_id().is_empty());
    }

    #[test]
    fn language_ids_contain_grammar_id() {
        assert!(AstroParser::language_ids().contains(&AstroParser::grammar_id()));
    }

    #[test]
    fn detect_language_astro() {
        assert_eq!(
            AstroParser::detect_language("Page.astro".to_string(), "".to_string()),
            "astro"
        );
    }

    #[test]
    fn detect_language_unknown() {
        assert_eq!(
            AstroParser::detect_language("main.ts".to_string(), "".to_string()),
            ""
        );
    }

    #[test]
    fn empty_source_valid_json() {
        let out = process_impl("", "Page.astro");
        serde_json::from_str::<serde_json::Value>(&out).expect("valid JSON");
    }

    #[test]
    fn frontmatter_and_template_extracted() {
        let src = "---\nimport Component from './Component.astro';\nconst title = 'Hello';\n---\n<h1>{title}</h1>";
        let parsed = parse_astro(src);
        assert!(parsed.frontmatter.is_some(), "should have frontmatter");
        assert!(parsed.template.is_some(), "should have template");
    }

    #[test]
    fn no_frontmatter() {
        let src = "<h1>Hello</h1>";
        let parsed = parse_astro(src);
        assert!(parsed.frontmatter.is_none(), "no frontmatter expected");
        assert!(parsed.template.is_some(), "template expected");
    }

    #[test]
    fn process_returns_valid_json_with_frontmatter() {
        let src = "---\nconst x = 1;\n---\n<p>x is {x}</p>";
        let out = process_impl(src, "Page.astro");
        let v: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        let children = v["children"].as_array().expect("children array");
        assert!(children
            .iter()
            .any(|c| c["node_type"] == "frontmatter_block"));
        assert!(children.iter().any(|c| c["node_type"] == "template_body"));
        assert!(children.iter().any(|c| c["children"]
            .as_array()
            .is_some_and(|nested| nested.iter().any(|n| n["label"] == "x"))));
    }

    #[test]
    fn example_extracts_component_children() {
        let example = AstroParser::example("astro".to_string());
        let out = process_impl(&example.new, "Page.astro");
        let v: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        let labels = collect_labels(&v);
        assert!(labels.iter().any(|label| label == "year"));
        assert!(labels.iter().any(|label| label == "meta"));
        assert!(labels.iter().any(|label| label == "header"));
        assert!(labels.iter().any(|label| label == "main"));
    }

    #[test]
    fn source_spans_anchor_charset_edits_and_frontmatter_values() {
        let old = "---\nconst title = \"My Site\";\n---\n<html><meta charset=\"UTF-8\" /></html>\n";
        let changed_charset = old.replace("UTF-8", "UTF-9");
        let changed_title = old.replace("My Site", "My SiteX");
        for src in [old, changed_charset.as_str(), changed_title.as_str()] {
            let parsed: serde_json::Value =
                serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
            let attribute_label = if src.contains("UTF-9") {
                "charset=UTF-9"
            } else {
                "charset=UTF-8"
            };
            let attr = find_label(&parsed, attribute_label).expect("attribute visible");
            let line = src.lines().nth(3).unwrap();
            let raw_attr = if src.contains("UTF-9") {
                "charset=\"UTF-9\""
            } else {
                "charset=\"UTF-8\""
            };
            let attr_start = line.find(raw_attr).unwrap() as u64;
            assert_eq!(attr["position"], serde_json::json!({
                "start_line": 3, "start_col": attr_start,
                "end_line": 3, "end_col": attr_start + raw_attr.len() as u64
            }));
            let rhs = if src.contains("My SiteX") {
                "\"My SiteX\""
            } else {
                "\"My Site\""
            };
            let value = find_label(&parsed, rhs).expect("frontmatter RHS visible");
            let rhs_start = src.lines().nth(1).unwrap().find(rhs).unwrap() as u64;
            assert_eq!(value["position"], serde_json::json!({
                "start_line": 1, "start_col": rhs_start,
                "end_line": 1, "end_col": rhs_start + rhs.len() as u64
            }));
        }
    }

    #[test]
    fn attribute_spans_account_for_inline_tags_and_utf8_prefixes() {
        let src = "<p title=\"café\"></p><meta charset=\"UTF-8\" />";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        for (label, raw) in [
            ("title=café", "title=\"café\""),
            ("charset=UTF-8", "charset=\"UTF-8\""),
        ] {
            let child = find_label(&tree, label).expect("semantic attribute missing");
            let start = src.find(raw).unwrap() as u64;
            assert_eq!(child["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
        }
    }

    #[test]
    fn attribute_spans_preserve_whitespace_before_tag_names() {
        let src = "<  meta charset=\"UTF-8\" />";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        let child = find_label(&tree, "charset=UTF-8")
            .expect("attribute visible after leading tag whitespace");
        let raw = "charset=\"UTF-8\"";
        let start = src.find(raw).unwrap() as u64;
        assert_eq!(child["position"], serde_json::json!({
            "start_line": 0, "start_col": start,
            "end_line": 0, "end_col": start + raw.len() as u64
        }));
    }


    #[test]
    fn attribute_spans_preserve_quoted_whitespace_gt_and_unicode() {
        let src = "<a title=\"first > second\" data-note='café au lait'></a><a title=\"after\"/>";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        for (label, raw) in [
            ("title=first > second", "title=\"first > second\""),
            ("data-note=café au lait", "data-note='café au lait'"),
            ("title=after", "title=\"after\""),
        ] {
            let child = find_label(&tree, label)
                .unwrap_or_else(|| panic!("missing original attribute: {label}"));
            let start = src.find(raw).unwrap() as u64;
            assert_eq!(child["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
        }
        assert!(find_label(&tree, "second\"").is_none(),
            "quoted whitespace must not fabricate an attribute");
    }

    #[test]
    fn attribute_spans_preserve_braced_comparisons_and_spacing() {
        let src = "<button disabled={value > 1 ? true : false} title=\"a b\">go</button>";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        for (label, raw) in [
            ("disabled=value > 1 ? true : false", "disabled={value > 1 ? true : false}"),
            ("title=a b", "title=\"a b\""),
        ] {
            let child = find_label(&tree, label)
                .unwrap_or_else(|| panic!("missing JSX attribute: {label}"));
            let start = src.find(raw).unwrap() as u64;
            assert_eq!(child["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
        }
    }

    #[test]
    fn unfinished_quoted_attrs_do_not_panic_or_fabricate_complete_spans() {
        for src in ["<meta title=\"unfinished >", "<p title={unfinished >"] {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
            assert!(tree.is_object());
        }
    }


    #[test]
    fn postfix_increment_and_decrement_are_division_not_regex_in_attributes() {
        for source in [
            "<div title={value++ / divisor}></div><p id=\"after\"/>",
            "<div title={value-- / divisor}></div><p id=\"after\"/>",
        ] {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(source, "Page.astro")).unwrap();
            let later = find_label(&tree, "id=after")
                .expect("postfix operator must not swallow closing tag or next element");
            let raw = "id=\"after\"";
            let start = source.find(raw).unwrap() as u64;
            assert_eq!(later["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
            let expected = if source.contains("++") {
                "title=value++ / divisor"
            } else {
                "title=value-- / divisor"
            };
            assert!(find_label(&tree, expected).is_some(),
                "source attribute must survive the operator");
        }
    }

    #[test]
    fn nested_jsx_markup_inside_interpolation_retains_its_attributes() {
        let source = "{items.map(item => <p id=\"inside\">{item}</p>)}<p id=\"after\"/>";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(source, "Page.astro")).unwrap();
        for (label, raw) in [
            ("id=inside", "id=\"inside\""),
            ("id=after", "id=\"after\""),
        ] {
            let attr = find_label(&tree, label)
                .unwrap_or_else(|| panic!("missing nested JSX attribute {label}"));
            let start = source.find(raw).unwrap() as u64;
            assert_eq!(attr["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
        }
    }

    #[test]
    fn js_comments_and_regex_braces_do_not_hide_following_template_elements() {
        for source in [
            "<p>{/* don't remove */ value}</p><p id=\"after\"/>",
            "<p>{/{/.test(value)}</p><p id=\"after\"/>",
            "<p>{\"<!--\"}</p><p id=\"after\"/>",
        ] {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(source, "Page.astro")).unwrap();
            let later = find_label(&tree, "id=after")
                .expect("JS lexical body must not consume following template markup");
            let raw = "id=\"after\"";
            let start = source.find(raw).unwrap() as u64;
            assert_eq!(later["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
        }
    }

    #[test]
    fn jsx_backtick_literals_do_not_swallow_later_elements() {
        let src = "<div title={`it's fine`}></div><p id=\"after\"/>";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        for (label, raw) in [
            ("title=`it's fine`", "title={`it's fine`}"),
            ("id=after", "id=\"after\""),
        ] {
            let attr = find_label(&tree, label)
                .unwrap_or_else(|| panic!("missing template attribute: {label}"));
            let start = src.find(raw).unwrap() as u64;
            assert_eq!(attr["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
        }
    }

    #[test]
    fn html_comments_do_not_consume_subsequent_tag_attributes() {
        let src = "<!-- don't remove <x> --><p id=\"after\"/>";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        let attr = find_label(&tree, "id=after").expect("paragraph after comment");
        let raw = "id=\"after\"";
        let start = src.find(raw).unwrap() as u64;
        assert_eq!(attr["position"], serde_json::json!({
            "start_line": 0, "start_col": start,
            "end_line": 0, "end_col": start + raw.len() as u64
        }));
        assert!(find_label(&tree, "x").is_none(),
            "HTML comment tags must not become semantic elements");
    }

    #[test]
    fn multiline_comments_do_not_swallow_later_lines() {
        let src = "<!-- don't parse\n<x title='wrong'>\n--> <p id='kept' />";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        assert!(find_label(&tree, "title=wrong").is_none());
        let attr = find_label(&tree, "id=kept").expect("valid tag following comment");
        let last_line = src.lines().nth(2).unwrap();
        let start = last_line.find("id='kept'").unwrap() as u64;
        assert_eq!(attr["position"], serde_json::json!({
            "start_line": 2, "start_col": start,
            "end_line": 2, "end_col": start + "id='kept'".len() as u64
        }));
    }


    #[test]
    fn html_literal_backslash_does_not_escape_closing_attribute_quote() {
        let src = r#"<div title="C:\"></div><p id="after"/>"#;
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        for (label, raw) in [
            (r#"title=C:\"#, r#"title="C:\""#),
            ("id=after", r#"id="after""#),
        ] {
            let attr = find_label(&tree, label)
                .unwrap_or_else(|| panic!("missing HTML attribute: {label}"));
            let start = src.find(raw).unwrap() as u64;
            assert_eq!(attr["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + raw.len() as u64
            }));
        }
    }

    #[test]
    fn javascript_string_escaping_inside_braces_still_works() {
        let src = r#"<div title={value === "a\"b" ? 1 : 2}></div><p id="after"/>"#;
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        assert!(find_label(&tree, "id=after").is_some());
        let raw = r#"title={value === "a\"b" ? 1 : 2}"#;
        let start = src.find(raw).unwrap() as u64;
        let attr = find_label(&tree, r#"title=value === "a\"b" ? 1 : 2"#)
            .expect("braced JS string attribute survived");
        assert_eq!(attr["position"], serde_json::json!({
            "start_line": 0, "start_col": start,
            "end_line": 0, "end_col": start + raw.len() as u64
        }));
    }

    #[test]
    fn raw_text_script_style_comment_markers_do_not_consume_later_tags() {
        for (src, next_line) in [
            ("<script>\nconst marker = \"<!--\";\n</script>\n<p id=\"after\"/>", 3),
            ("<style>\np:after { content: \"<!--\"; }\n</style>\n<p id=\"after\"/>", 3),
            ("<script>const marker=\"<!--\";</script><p id=\"after\"/>", 0),
        ] {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
            let attr = find_label(&tree, "id=after")
                .expect("raw-text JS/CSS comment marker cannot hide following tag");
            let line = src.lines().nth(next_line).unwrap();
            let start = line.find("id=\"after\"").unwrap() as u64;
            assert_eq!(attr["position"], serde_json::json!({
                "start_line": next_line, "start_col": start,
                "end_line": next_line, "end_col": start + "id=\"after\"".len() as u64
            }));
        }
    }

    #[test]
    fn html_comments_never_create_fake_interpolations() {
        let src = "<!-- {hidden} --> <p>{visible}</p>\n<!-- {also_hidden}\n more {also_hidden} --> <p>{also_visible}</p>";
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        assert!(find_label(&tree, "hidden").is_none());
        assert!(find_label(&tree, "also_hidden").is_none());
        for (label, line_index) in [("visible", 0), ("also_visible", 2)] {
            let attr = find_label(&tree, label).expect("visible template interpolation");
            let line = src.lines().nth(line_index).unwrap();
            let start = line.find(label).unwrap() as u64;
            assert_eq!(attr["position"], serde_json::json!({
                "start_line": line_index,
                "start_col": start,
                "end_line": line_index,
                "end_col": start + label.len() as u64
            }));
        }
    }

    #[test]
    fn capitalized_astro_components_keep_slot_tags_and_interpolations() {
        for tag in ["Script", "Style"] {
            let src = format!(
                "<{tag}><p id=\"inside\">{{value}}</p></{tag}><p id=\"after\"/>"
            );
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(&src, "Page.astro")).unwrap();
            for (label, raw) in [
                ("id=inside", "id=\"inside\""),
                ("value", "value"),
                ("id=after", "id=\"after\""),
            ] {
                let node = find_label(&tree, label)
                    .unwrap_or_else(|| panic!("component {tag} suppressed {label}"));
                let at = src.find(raw).unwrap() as u64;
                assert_eq!(node["position"], serde_json::json!({
                    "start_line": 0, "start_col": at,
                    "end_line": 0, "end_col": at + raw.len() as u64
                }), "component {tag}, node {label}");
            }
        }
        // Lowercase native tags still suppress raw-text interpolation
        // instead of inventing template nodes out of JavaScript/CSS.
        for tag in ["script", "style"] {
            let src = format!(
                "<{tag}>const marker = \"{{not_an_interpolation}}\";</{tag}><p id=\"after\"/>"
            );
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(&src, "Page.astro")).unwrap();
            assert!(find_label(&tree, "not_an_interpolation").is_none());
            assert!(find_label(&tree, "id=after").is_some());
        }
    }

    #[test]
    fn jsx_attribute_comments_do_not_swallow_later_elements_or_spans() {
        for src in [
            "<div title={/* don't remove */ value}></div><p id=\"after\"/>",
            "<div title={/* don't } > parse */ value}></div><p id=\"after\"/>",
            "<div title={/* café ' } > */ value}></div><p id=\"after\"/>",
        ] {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
            let attr = find_label(&tree, "id=after")
                .expect("a JS comment must not swallow following HTML tags");
            let raw = "id=\"after\"";
            let at = src.find(raw).unwrap() as u64;
            assert_eq!(attr["position"], serde_json::json!({
                "start_line": 0, "start_col": at,
                "end_line": 0, "end_col": at + raw.len() as u64
            }));
            let first_attr = find_label(&tree, "title=/* don't remove */ value")
                .or_else(|| find_label(&tree, "title=/* don't } > parse */ value"))
                .or_else(|| find_label(&tree, "title=/* café ' } > */ value"))
                .expect("JS attribute containing comment should survive");
            let start = src.find("title={").unwrap() as u64;
            let end = src.find("}></div>").unwrap() as u64 + 1;
            assert_eq!(first_attr["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": end
            }));
        }
    }

    #[test]
    fn jsx_regex_character_classes_do_not_become_comments() {
        let src = r#"<div title={/[/*]/.test(value)}></div><p id="after"/>"#;
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
        for (label, raw) in [
            ("title=/[/*]/.test(value)", "title={/[/*]/.test(value)}"),
            ("id=after", r#"id="after""#),
        ] {
            let node = find_label(&tree, label)
                .unwrap_or_else(|| panic!("JS regex character class swallowed {label}"));
            let at = src.find(raw).unwrap() as u64;
            assert_eq!(node["position"], serde_json::json!({
                "start_line": 0, "start_col": at,
                "end_line": 0, "end_col": at + raw.len() as u64
            }));
        }
    }

    #[test]
    fn html_comment_markers_inside_interpolation_strings_are_not_comments() {
        for src in [
            r#"<p>{"<!--"}</p><p id="after"/>"#,
            r#"<p>{"café<!--"}</p><p id="after"/>"#,
            r#"<p>{'<!--'}</p><p id="after"/>"#,
        ] {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
            let text = if src.contains("café") {
                r#""café<!--""#
            } else if src.contains("'<!--'") {
                "'<!--'"
            } else {
                r#""<!--""#
            };
            let interpolation = find_label(&tree, text)
                .unwrap_or_else(|| panic!("lost source interpolation {text}"));
            let at = src.find(text).unwrap() as u64;
            assert_eq!(interpolation["position"], serde_json::json!({
                "start_line": 0, "start_col": at,
                "end_line": 0, "end_col": at + text.len() as u64
            }), "{src}");
            let later = find_label(&tree, "id=after")
                .expect("quoted comment marker must not hide next element");
            let at = src.find(r#"id="after""#).unwrap() as u64;
            assert_eq!(later["position"], serde_json::json!({
                "start_line": 0, "start_col": at,
                "end_line": 0, "end_col": at + r#"id="after""#.len() as u64
            }), "{src}");
        }
    }

    #[test]
    fn interpolation_source_spans_balance_js_comments_regex_and_nested_braces() {
        for (src, expected) in [
            (
                "<p>{/* don't } remove */ value}</p><p id=\"after\"/>",
                "/* don't } remove */ value",
            ),
            (
                "<p>{/[{}]/.test(text) ? {count: 1} : null}</p><p id=\"after\"/>",
                "/[{}]/.test(text) ? {count: 1} : null",
            ),
            (
                "<p>{\"café }\" + ({v: 1}).v}</p><p id=\"after\"/>",
                "\"café }\" + ({v: 1}).v",
            ),
        ] {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(src, "Page.astro")).unwrap();
            let node = find_label(&tree, expected)
                .unwrap_or_else(|| panic!("missing complete Rust interpolation: {expected}"));
            let start = src.find(expected).unwrap() as u64;
            assert_eq!(node["position"], serde_json::json!({
                "start_line": 0, "start_col": start,
                "end_line": 0, "end_col": start + expected.len() as u64
            }), "source span for {src}");
            assert!(find_label(&tree, "id=after").is_some(),
                "lexical bodies must not swallow following markup: {src}");
        }
    }

    fn nodes_of_type(value: &serde_json::Value, node_type: &str) -> Vec<serde_json::Value> {
        let mut found = Vec::new();
        if value["node_type"] == node_type {
            found.push(value.clone());
        }
        if let Some(children) = value["children"].as_array() {
            for child in children {
                found.extend(nodes_of_type(child, node_type));
            }
        }
        found
    }

    fn text_facts(src: &str) -> Vec<(String, serde_json::Value)> {
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "assessment.astro")).unwrap();
        nodes_of_type(&tree, "text")
            .into_iter()
            .map(|n| (n["label"].as_str().unwrap().to_string(), n["position"].clone()))
            .collect()
    }

    fn span(line: u64, start: usize, end: usize) -> serde_json::Value {
        serde_json::json!({
            "start_line": line, "start_col": start, "end_line": line, "end_col": end
        })
    }

    // Issue #17: web-astro-child_text, web-astro-unicode and
    // web-astro-external-button-text (exact old/new assessment pairs).
    #[test]
    fn static_template_text_is_a_semantic_fact_with_source_spans() {
        for (src, text) in [
            ("<main><p>Ready</p></main>\n", "Ready"),
            ("<main><p>Failed</p></main>\n", "Failed"),
            ("<p>你好，世界</p>\n", "你好，世界"),
            ("<p>你好，朋友</p>\n", "你好，朋友"),
            ("<button>Click</button>", "Click"),
            ("<button>Stop</button>", "Stop"),
        ] {
            let start = src.find(text).unwrap();
            assert_eq!(
                text_facts(src),
                vec![(text.to_string(), span(0, start, start + text.len()))],
                "{src}"
            );
        }
        assert_ne!(
            process_impl("<p>你好，世界</p>\n", "a.astro"),
            process_impl("<p>你好，朋友</p>\n", "a.astro")
        );
    }

    #[test]
    fn start_tag_whitespace_and_identity_keep_text_facts_equal() {
        let labels = |src: &str| -> Vec<String> {
            text_facts(src).into_iter().map(|(label, _)| label).collect()
        };
        assert_eq!(labels("<button>Click</button>"), labels("<button >Click</button>"));
        assert_eq!(text_facts("<button >Click</button>"), vec![("Click".to_string(), span(0, 9, 14))]);
        // HTML collapses inter-word whitespace; the label follows that.
        assert_eq!(labels("<p>Hello   world</p>"), labels("<p>Hello world</p>"));
    }

    #[test]
    fn text_excludes_markup_comments_raw_text_and_interpolations() {
        let src = concat!(
            "<!-- hidden note -->\n",
            "<script>const x = \"not text\";</script>\n",
            "<div\n",
            "  class=\"multi line\"\n",
            ">Inside {value} after</div>\n",
            "Total: {a < b ? 1 : 2} items\n",
            "a < b"
        );
        let labels: Vec<String> = text_facts(src).into_iter().map(|(l, _)| l).collect();
        // HTML collapses the line break between `items` and `a < b` (#21).
        assert_eq!(labels, vec!["Inside", "after", "Total:", "items a < b"]);
        let facts = text_facts(src);
        let line4 = src.lines().nth(4).unwrap();
        assert_eq!(facts[0].1, span(4, line4.find("Inside").unwrap(), line4.find("Inside").unwrap() + 6));
        // Interpolation facts are unchanged by text projection.
        let tree: serde_json::Value = serde_json::from_str(&process_impl(src, "a.astro")).unwrap();
        assert!(find_label(&tree, "value").is_some());
        assert!(find_label(&tree, "a < b ? 1 : 2").is_some());
    }

    // core#272 / web-astro-preservation: equivalent JS quote spellings in
    // frontmatter decode to the same declaration value.
    #[test]
    fn frontmatter_string_literals_compare_by_decoded_value() {
        let value_of = |src: &str| -> (String, serde_json::Value) {
            let tree: serde_json::Value =
                serde_json::from_str(&process_impl(src, "assessment.astro")).unwrap();
            let node = nodes_of_type(&tree, "declaration_value").remove(0);
            (node["label"].as_str().unwrap().to_string(), node["position"].clone())
        };
        let old = "---\nconst title = 'Ready';\n---\n<h1>{title}</h1>\n";
        let new = "---\nconst title = \"Ready\";\n---\n<h1>{title}</h1>\n";
        assert_eq!(value_of(old), ("\"Ready\"".to_string(), span(1, 14, 21)));
        assert_eq!(value_of(new), ("\"Ready\"".to_string(), span(1, 14, 21)));
        assert_eq!(value_of("---\nconst t = `Ready`;\n---\n").0, "\"Ready\"");
        assert_eq!(value_of("---\nconst t = 'it\\'s';\n---\n").0, "\"it's\"");
        assert_eq!(value_of("---\nconst t = \"it's\";\n---\n").0, "\"it's\"");
        assert_eq!(value_of("---\nconst t = '\\u0041\\x42\\u{43}';\n---\n").0, "\"ABC\"");
        // Genuinely different values and escapes stay distinct.
        assert_ne!(value_of("---\nconst t = 'a\\nb';\n---\n").0,
                   value_of("---\nconst t = 'anb';\n---\n").0);
        assert_ne!(value_of(old).0, value_of("---\nconst title = 'Failed';\n---\n").0);
        // Non-literals keep their source spelling.
        for raw in ["'a' + 'b'", "`hi ${name}`", "'\\1'", "count + 1"] {
            let src = format!("---\nconst t = {raw};\n---\n");
            assert_eq!(value_of(&src).0, raw);
        }
    }

    // Exact examples from issues #6 and #10 not already covered verbatim.
    #[test]
    fn issue_6_and_10_exact_examples() {
        for (src, label, raw) in [
            ("<a title=\"first second\" />", "title=first second", "title=\"first second\""),
            ("<a title=\"left > right\" />", "title=left > right", "title=\"left > right\""),
        ] {
            let tree: serde_json::Value = serde_json::from_str(&process_impl(src, "a.astro")).unwrap();
            let node = find_label(&tree, label).expect(label);
            let at = src.find(raw).unwrap();
            assert_eq!(node["position"], span(0, at, at + raw.len()));
            assert!(find_label(&tree, "second\"").is_none());
            assert!(nodes_of_type(&tree, "text").is_empty(), "{src}");
        }
        let src = "<Script>\n<p id=\"inside\">{value}</p>\n</Script>\n<p id=\"after\"/>";
        let tree: serde_json::Value = serde_json::from_str(&process_impl(src, "a.astro")).unwrap();
        for (label, line) in [("id=inside", 1), ("value", 1), ("id=after", 3)] {
            let node = find_label(&tree, label).expect(label);
            assert_eq!(node["position"]["start_line"], line);
        }
    }

    fn find_label<'a>(value: &'a serde_json::Value, label: &str)
        -> Option<&'a serde_json::Value>
    {
        if value.get("label").and_then(|v| v.as_str()) == Some(label) {
            return Some(value);
        }
        value.get("children").and_then(|c| c.as_array())
            .and_then(|children| children.iter().find_map(|child| find_label(child, label)))
    }

    fn collect_labels(value: &serde_json::Value) -> Vec<String> {
        let mut labels = Vec::new();
        if let Some(label) = value["label"].as_str() {
            labels.push(label.to_string());
        }
        if let Some(children) = value["children"].as_array() {
            for child in children {
                labels.extend(collect_labels(child));
            }
        }
        labels
    }


    /// (node_type, label) of every template node in document order, positions
    /// dropped: the facts a layout-only edit must leave unchanged.
    fn facts(src: &str) -> Vec<(String, String)> {
        fn walk(v: &serde_json::Value, out: &mut Vec<(String, String)>) {
            if let Some(children) = v["children"].as_array() {
                for child in children {
                    out.push((
                        child["node_type"].as_str().unwrap().to_string(),
                        child["label"].as_str().unwrap().to_string(),
                    ));
                    walk(child, out);
                }
            }
        }
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "a.astro")).unwrap();
        let mut out = Vec::new();
        walk(&tree["children"][0], &mut out);
        out
    }

    /// Structural hashes of the template's facts (the template_body hash
    /// itself is a raw content hash, so layout always changes it by design).
    fn tree_hash(src: &str) -> Vec<String> {
        let tree: serde_json::Value =
            serde_json::from_str(&process_impl(src, "a.astro")).unwrap();
        tree["children"][0]["children"].as_array().unwrap().iter()
            .map(|c| c["structural_hash"].as_str().unwrap().to_string())
            .collect()
    }

    // Issue #19: a multi-line <script>/<style> opening tag still starts raw text.
    #[test]
    fn multiline_raw_text_opening_tag_masks_its_body() {
        for (single, multi) in [
            ("<script type=\"module\">\nconst secret = \"hidden\";\n</script>\n",
             "<script\n type=\"module\"\n>\nconst secret = \"hidden\";\n</script>\n"),
            ("<style lang=\"css\">\np { color: red; }\n</style>\n",
             "<style\n  lang=\"css\">\np { color: red; }\n</style>\n"),
        ] {
            assert!(text_facts(multi).is_empty(), "{multi:?}: {:?}", text_facts(multi));
            assert_eq!(facts(multi), facts(single), "{multi:?}");
            assert_eq!(tree_hash(multi), tree_hash(single), "{multi:?}");
        }
        // Element and attribute spans stay source-anchored across lines.
        let tree: serde_json::Value = serde_json::from_str(&process_impl(
            "<script\n type=\"module\"\n>\nx\n</script>\n", "a.astro")).unwrap();
        let element = &nodes_of_type(&tree, "element")[0];
        assert_eq!(element["position"], serde_json::json!({
            "start_line": 0, "start_col": 0, "end_line": 2, "end_col": 1}));
        assert_eq!(nodes_of_type(&tree, "attribute")[0]["position"], span(1, 1, 14));
        // A self-closing multi-line <script ... /> does not open raw text.
        assert_eq!(text_facts("<script\n src=\"a.js\" />\n<p>shown</p>\n")[0].0, "shown");
    }

    // Issue #20: JSX inside a multi-line opening tag's attribute is kept.
    #[test]
    fn multiline_opening_tag_keeps_attribute_jsx() {
        let single = "<div prop={items.map(x => <span title=\"kept\">{x}</span>)}>After</div>\n";
        let multi = "<div\n prop={items.map(x => <span title=\"kept\">{x}</span>)}\n>After</div>\n";
        assert_eq!(facts(multi), facts(single));
        assert_eq!(tree_hash(multi), tree_hash(single));
        let labels: Vec<String> = facts(multi).into_iter().map(|(_, l)| l).collect();
        assert!(labels.iter().any(|l| l.contains("<span title=\"kept\">")), "{labels:?}");
        assert_ne!(tree_hash(multi), tree_hash(&multi.replace("kept", "gone")));
        assert_eq!(text_facts(multi).into_iter().map(|(l, _)| l).collect::<Vec<_>>(), ["After"]);
    }

    // Issue #21: HTML whitespace collapsing spans source-line boundaries.
    #[test]
    fn text_reflow_across_lines_is_not_semantic() {
        let one = "<p>Hello world</p>";
        for reflowed in ["<p>Hello\nworld</p>", "<p>Hello  \n   world</p>", "<p>Hello\n\nworld</p>"] {
            assert_eq!(facts(reflowed), facts(one), "{reflowed:?}");
            assert_eq!(tree_hash(reflowed), tree_hash(one), "{reflowed:?}");
        }
        let facts_multi = text_facts("<p>Hello\n  world</p>");
        assert_eq!(facts_multi, vec![("Hello world".to_string(), serde_json::json!({
            "start_line": 0, "start_col": 3, "end_line": 1, "end_col": 7}))]);
        assert_ne!(tree_hash("<p>Hello\nworld</p>"), tree_hash("<p>Hello\nthere</p>"));
        // Markup between lines still separates text runs.
        assert_eq!(text_facts("<p>Hello</p>\n<p>world</p>").len(), 2);
        assert_eq!(text_facts("<p>Hello\n<br>\nworld</p>").len(), 2);
        // An unterminated multi-line tag keeps its interpolations.
        assert!(facts("<div\n a={value}\n").contains(&("interpolation".into(), "value".into())));
    }

    // Issue #24: the source of a native <style> (also inside <noscript>) or
    // <script> element is one raw_text fact, so CSS/JS edits are semantic.
    #[test]
    fn raw_text_style_and_script_bodies_are_semantic_facts() {
        for (old, new) in [
            ("<noscript><style>div { color: red; }</style></noscript>\n",
             "<noscript><style>divx { color: red; }</style></noscript>\n"),
            ("<style>div { color: red; }</style>\n", "<style>div { color: blue; }</style>\n"),
            ("<style>div { color: red; }</style>\n", "<style>divx { color: red; }</style>\n"),
            ("<script>const a = 1;</script>\n", "<script>const a = 2;</script>\n"),
        ] {
            assert_ne!(facts(old), facts(new), "{old:?} -> {new:?}");
            assert_ne!(tree_hash(old), tree_hash(new), "{old:?} -> {new:?}");
        }
        let src = "<noscript><style>div { color: red; }</style></noscript>\n";
        let tree: serde_json::Value = serde_json::from_str(&process_impl(src, "a.astro")).unwrap();
        let raw = nodes_of_type(&tree, "raw_text");
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0]["label"], "div { color: red; }");
        let at = src.find("div {").unwrap();
        assert_eq!(raw[0]["position"], span(0, at, at + "div { color: red; }".len()));
        // A multi-line body is one fact spanning its non-blank source; its
        // layout is not semantic, but string contents stay verbatim.
        let multi = "<style>\n  div {\n    color: red;\n  }\n</style>\n<p id=\"after\"/>\n";
        let tree: serde_json::Value = serde_json::from_str(&process_impl(multi, "a.astro")).unwrap();
        let raw = nodes_of_type(&tree, "raw_text");
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0]["label"], "div { color: red; }");
        assert_eq!(raw[0]["position"], serde_json::json!({
            "start_line": 1, "start_col": 2, "end_line": 3, "end_col": 3}));
        assert!(find_label(&tree, "id=after").is_some());
        assert_eq!(facts(multi.split("<p").next().unwrap()), facts("<style>div { color: red; }</style>"));
        assert_ne!(facts("<style>p:after { content: \"a  b\"; }</style>"),
                   facts("<style>p:after { content: \"a b\"; }</style>"));
        // Raw text is never static text, and an empty body has no fact.
        assert!(text_facts(multi).is_empty());
        assert!(facts("<style></style>").iter().all(|(t, _)| t != "raw_text"));
    }

    // Issue #23: a braced attribute value spread over several lines.
    #[test]
    fn multiline_braced_attribute_value_is_layout_independent() {
        let single = "<div prop={items.map(x => <span title=\"kept\">{x}</span>)}>After</div>\n";
        let multi = "<div prop={items.map(x =>\n   <span title=\"kept\">{x}</span>)}>After</div>\n";
        assert_eq!(facts(multi), facts(single));
        assert_eq!(tree_hash(multi), tree_hash(single));
        let reindented = multi.replace("\n   <span", "\n        <span");
        assert_eq!(facts(&reindented), facts(multi));
        assert_eq!(tree_hash(&reindented), tree_hash(multi));
        let edited = multi.replace("kept", "gone");
        assert_ne!(facts(&edited), facts(multi));
        assert_ne!(tree_hash(&edited), tree_hash(multi));
        // The interpolation fact is the complete expression at its true start.
        let tree: serde_json::Value = serde_json::from_str(&process_impl(multi, "a.astro")).unwrap();
        let interpolations = nodes_of_type(&tree, "interpolation");
        assert_eq!(interpolations.len(), 1, "{interpolations:?}");
        assert_eq!(interpolations[0]["label"],
                   "items.map(x => <span title=\"kept\">{x}</span>)");
        assert_eq!(interpolations[0]["position"], serde_json::json!({
            "start_line": 0, "start_col": 11, "end_line": 1, "end_col": 33}));
        assert!(find_label(&tree, "prop=items.map(x => <span title=\"kept\">{x}</span>)").is_some());
        // Whitespace inside string literals and after a line comment is kept.
        assert_ne!(facts("<a t={\"a  b\"}/>"), facts("<a t={\"a b\"}/>"));
        assert_ne!(facts("<a t={f(// c\n x)}/>"), facts("<a t={f(// c x)}/>"));
    }

    // More than one space after a keyword hid the statement: "Delete variable_declaration('title')".
    #[test]
    fn the_amount_of_space_between_words_of_a_statement_does_not_matter() {
        for (old, new) in [
            ("const title = 'a';", "const  title = 'a';"),
            ("let n = new Date().getTime();", "let \t n = new  Date().getTime();"),
            ("var x = 1;", "var  x  =  1;"),
            ("const x = a / b / c;", "const x = a  /  b  /  c;"),
            ("import { A } from './a';", "import  {  A  }  from './a';"),
        ] {
            let page = |line: &str| format!("---\n{line}\n---\n<p/>\n");
            assert_eq!(facts(&page(old)), facts(&page(new)), "{new}");
        }
        let tree: serde_json::Value = serde_json::from_str(&process_impl("---\n  const  title = 1;\n---\n", "a.astro")).unwrap();
        let declaration = &nodes_of_type(&tree, "variable_declaration")[0];
        assert_eq!(declaration["label"], "title");
        assert_eq!(declaration["position"], serde_json::json!({
            "start_line": 1, "start_col": 9, "end_line": 1, "end_col": 14}));
        // Spaces in a text count, and so does having none.
        for (old, new) in [("const a = f('x y');", "const a = f('x  y');"), ("const a = `x y` + b;", "const a = `x  y` + b;"),
            ("const a = new Date();", "const a = newDate();"),
            ("const a = /x y/;", "const a = /x  y/;"), ("const a = (b) => /x y/.test(b);", "const a = (b) => /x  y/.test(b);"),
            ("const a = () => { return /['\"]x y/ };", "const a = () => { return /['\"]x  y/ };"), ("const a = 1;", "consta = 1;")] {
            let page = |line: &str| format!("---\n{line}\n---\n<p/>\n");
            assert_ne!(facts(&page(old)), facts(&page(new)), "{new}");
        }
    }
}

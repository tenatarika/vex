//! Symbol + import extraction — the main seam consumed by `parse::mod`, which
//! calls the `_with_tree` core with the one tree it parses per file. Both the
//! SCM query and `body_tokens` ride that same tree: the SCM query
//! (from `parse::queries`) captures named symbols and import sites,
//! and per-symbol `body_tokens` are populated via `super::body`'s
//! `extract_body_tokens` walker.
//!
//! Isolated from the AST classifiers in `refs.rs` and the body-token
//! walker in `body.rs` so the high-level orchestration stays readable.

use anyhow::Result;
use streaming_iterator::StreamingIterator;
use tree_sitter::QueryCursor;

use crate::index::symbols::{ParsedRef, ParsedSymbol, SymbolKind};
use crate::parse::language::Language;
use crate::parse::parser_pool::parse_text;
use crate::parse::queries;
use crate::parse::NodeTextExt;

use super::body::extract_body_tokens;
use super::GrammarLoadError;

/// Extract symbols and AST-based import references in a single tree-sitter parse.
///
/// Returns `(symbols, imports)`. Each [`ParsedSymbol`] carries the captured
/// `name`, `kind`, `line`, `signature`, `doc`, and `body_tokens`; each
/// [`ParsedRef`] is an import-site reference with the `name` and a `context`
/// snippet of the source line. Errors as [`GrammarLoadError`] when the
/// language grammar fails to load (ABI mismatch, renamed AST node).
///
/// ```
/// use vex::parse::extractor::extract_symbols_and_imports;
/// use vex::parse::language::Language;
///
/// let src = "use std::collections::HashMap;\nfn main() {}";
/// let (symbols, imports) = extract_symbols_and_imports(src, Language::Rust).unwrap();
/// assert!(symbols.iter().any(|s| s.name == "main"));
/// assert!(imports.iter().any(|r| r.name == "HashMap"));
/// ```
pub fn extract_symbols_and_imports(
    content: &str,
    lang: Language,
) -> Result<(Vec<ParsedSymbol>, Vec<ParsedRef>)> {
    // Probe the query BEFORE parsing so a grammar-load failure outranks a parse
    // failure — the pipeline aggregates the former per language instead of
    // logging a per-file "parse failed". The core probes again (a `LazyLock`
    // deref, free) to get the query itself.
    symbol_query(lang)?;

    // v1.12.0 P3 — borrow a pooled per-thread parser instead of constructing
    // one per file. The Tree owns its data after parse(), so we can drop the
    // parser borrow before iterating with QueryCursor.
    let tree = parse_text(lang, content)?;
    extract_symbols_and_imports_with_tree(&tree, content, lang)
}

/// The language's symbol query, or [`GrammarLoadError`] if it failed to load.
///
/// Single source of that conversion: `parse_file` uses it as a pre-parse guard,
/// [`extract_symbols_and_imports`] as both guard and query source. Keeping one
/// helper stops the guard and the real probe from drifting apart — they must
/// produce the same error type, because `index::pipeline` downcasts to
/// [`GrammarLoadError`] to decide between a per-language summary and a per-file
/// parse warning.
pub(crate) fn symbol_query(lang: Language) -> Result<&'static tree_sitter::Query> {
    queries::try_get_query(lang).map_err(|e| {
        GrammarLoadError {
            lang,
            reason: e.to_string(),
        }
        .into()
    })
}

/// [`extract_symbols_and_imports`] over a tree the caller already parsed.
pub(crate) fn extract_symbols_and_imports_with_tree(
    tree: &tree_sitter::Tree,
    content: &str,
    lang: Language,
) -> Result<(Vec<ParsedSymbol>, Vec<ParsedRef>)> {
    let query = symbol_query(lang)?;

    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), content.as_bytes());

    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    // v1.12.0 P4 — precompute line slices once so the per-capture context
    // lookup is O(1) instead of `content.lines().nth(n)`'s O(line_count).
    // The match loop fires per captured symbol/import; on a 5k-LOC file
    // with a few hundred captures the old pattern was O(N × K) — small per
    // file but visible at workspace scale.
    let line_slices: Vec<&str> = content.lines().collect();

    while let Some(m) = matches.next() {
        for capture in m.captures {
            let capture_name = &query.capture_names()[capture.index as usize];
            let node = capture.node;
            let raw_name = node.node_text(content.as_bytes());
            if raw_name.is_empty() {
                continue;
            }
            let line = node.start_position().row + 1;

            if *capture_name == "import.name" {
                let context = line_slices.get(line - 1).map(|l| l.trim().to_string());
                imports.push(ParsedRef {
                    name: strip_import_quotes(raw_name).to_string(),
                    line,
                    context,
                });
                continue;
            }

            let kind = match *capture_name {
                "fn.name" => SymbolKind::Function,
                "struct.name" => SymbolKind::Struct,
                "enum.name" => SymbolKind::Enum,
                "trait.name" => SymbolKind::Trait,
                "impl.type" => SymbolKind::Impl,
                "impl.method" => SymbolKind::Method,
                "class.name" => SymbolKind::Class,
                "interface.name" => SymbolKind::Interface,
                "type.name" => SymbolKind::TypeAlias,
                "property.name" => SymbolKind::Property,
                "const.name" => SymbolKind::Constant,
                "heading.name" => SymbolKind::Heading,
                _ => continue,
            };

            let name = if lang == Language::Dart && kind == SymbolKind::Method {
                super::dart::declaration_identity(node, content.as_bytes())
                    .unwrap_or_else(|| raw_name.to_string())
            } else {
                raw_name.to_string()
            };

            let parent = definition_node(node, lang, kind);
            let signature = parent.map(|p| {
                let start = p.start_byte();
                let mut end = (start + 200).min(content.len());
                while end > start && !content.is_char_boundary(end) {
                    end -= 1;
                }
                let slice = &content[start..end];
                slice.lines().next().unwrap_or("").to_string()
            });

            // Headings have no doc comments; extract_doc_above would misidentify parent headings
            let doc = if kind == SymbolKind::Heading {
                None
            } else {
                parent
                    .filter(|_| lang == Language::Python)
                    .and_then(|def| python_docstring(def, content.as_bytes()))
                    .or_else(|| {
                        let attributes = parent
                            .map(|def| multiline_attributes(def, lang, &line_slices))
                            .unwrap_or_default();
                        extract_doc_above(&line_slices, line, lang, &attributes)
                    })
            };
            let body_tokens = parent.and_then(|def| extract_body_tokens(def, content, lang));

            symbols.push(ParsedSymbol {
                name,
                kind,
                line,
                signature,
                doc,
                body_tokens,
            });
        }
    }

    Ok((symbols, imports))
}

fn definition_node(
    node: tree_sitter::Node<'_>,
    lang: Language,
    kind: SymbolKind,
) -> Option<tree_sitter::Node<'_>> {
    let parent = node.parent();
    if lang != Language::Dart || !matches!(kind, SymbolKind::Function | SymbolKind::Method) {
        return parent;
    }
    let mut current = parent;
    while let Some(ancestor) = current {
        match ancestor.kind() {
            "function_declaration"
            | "method_declaration"
            | "class_definition"
            | "enum_declaration"
            | "mixin_declaration"
            | "extension_declaration"
            | "extension_type_declaration"
            | "type_alias"
            | "declaration" => {
                return Some(ancestor);
            }
            "program" | "class_body" => break,
            _ => current = ancestor.parent(),
        }
    }
    parent
}

/// Strip a single layer of matching surrounding quote-pair delimiters from
/// an import name captured by a tree-sitter query.
///
/// Some grammars expose string literals only as a single `(string)` node
/// (Lua tree-sitter-lua 0.5 when there are no escape sequences) or as a
/// `(string_literal)` containing the quotes verbatim (C/C++ `#include`).
/// Stripping the wrapping delimiters here means `vex usages util` matches
/// a Lua `require("util")` rather than failing because the stored name
/// is `"util"` (quotes included).
///
/// Handled pairs: `"..."`, `'...'`, `<...>` (C/C++ system includes), and
/// `[[...]]` (Lua long-bracket strings). Mismatched or empty inputs are
/// returned unchanged.
fn strip_import_quotes(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if matches!((first, last), (b'"', b'"') | (b'\'', b'\'') | (b'<', b'>')) {
            return &name[1..name.len() - 1];
        }
    }
    if bytes.len() >= 4 && name.starts_with("[[") && name.ends_with("]]") {
        return &name[2..name.len() - 2];
    }
    name
}

/// `true` for languages where `#` starts a line comment. Elsewhere a `#` line
/// is a preprocessor directive (C/C++/C#) or a Rust/PHP attribute and must not
/// become doc text.
fn hash_is_comment(lang: Language) -> bool {
    matches!(
        lang,
        Language::Python
            | Language::Ruby
            | Language::Bash
            | Language::Yaml
            | Language::Toml
            | Language::Php
    )
}

/// `true` when `trimmed` looks like an attribute/annotation/decorator line for
/// `lang` (single-line form only; conservative on purpose).
fn is_attribute_line(lang: Language, trimmed: &str) -> bool {
    match lang {
        Language::Rust => trimmed.starts_with("#[") || trimmed.starts_with("#!["),
        Language::Php => trimmed.starts_with("#["),
        Language::Java
        | Language::Kotlin
        | Language::TypeScript
        | Language::Swift
        | Language::Python => trimmed.starts_with('@'),
        Language::CSharp => trimmed.starts_with('[') && trimmed.ends_with(']'),
        _ => false,
    }
}

fn python_docstring(def: tree_sitter::Node<'_>, source: &[u8]) -> Option<String> {
    let body = def.child_by_field_name("body")?;
    let statement = first_non_comment(body)?;
    if statement.kind() != "expression_statement" {
        return None;
    }
    // A bare tuple can appear as several children of the statement, with
    // an anonymous comma even when there is only one item.
    let mut cursor = statement.walk();
    let mut parts = statement
        .children(&mut cursor)
        .filter(|child| !child.is_extra());
    let mut value = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    while value.kind() == "parenthesized_expression" {
        value = first_non_comment(value)?;
    }

    let mut text = String::new();
    if value.kind() == "concatenated_string" {
        let mut cursor = value.walk();
        for part in value
            .named_children(&mut cursor)
            .filter(|child| !child.is_extra())
        {
            text.push_str(python_string_content(part, source)?);
        }
    } else {
        text.push_str(python_string_content(value, source)?);
    }
    finish_doc(
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn first_non_comment(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    let mut cursor = node.walk();
    let first = node
        .named_children(&mut cursor)
        .find(|child| !child.is_extra());
    first
}

fn python_string_content<'a>(node: tree_sitter::Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    if node.kind() != "string" || node.has_error() {
        return None;
    }
    let start = node.named_child(0)?;
    let mut cursor = node.walk();
    let end = node.named_children(&mut cursor).last()?;
    if start.kind() != "string_start" || end.kind() != "string_end" {
        return None;
    }
    // A docstring is a string constant. Bytes and formatted literals do not
    // qualify. Preserve source spelling, including escapes.
    let prefix = start.node_text(source).split(['\'', '"']).next()?;
    if !matches!(prefix, "" | "r" | "R" | "u" | "U") {
        return None;
    }
    std::str::from_utf8(source.get(start.end_byte()..end.start_byte())?).ok()
}

fn multiline_attributes(
    definition: tree_sitter::Node<'_>,
    lang: Language,
    lines: &[&str],
) -> Vec<(usize, usize)> {
    let kinds: &[&str] = match lang {
        Language::Rust => &["attribute_item", "inner_attribute_item"],
        Language::Python | Language::TypeScript => &["decorator"],
        Language::Java | Language::Kotlin => &["annotation", "marker_annotation"],
        Language::Swift => &["attribute"],
        Language::CSharp | Language::Php => &["attribute_list"],
        _ => return Vec::new(),
    };
    let mut ranges = Vec::new();
    let mut record = |node: tree_sitter::Node<'_>| {
        let start = node.start_position();
        let end = node.end_position().row;
        // Don't skip past code that precedes the attribute on its first line.
        if start.row < end
            && !node.has_error()
            && lines
                .get(start.row)
                .and_then(|line| line.get(..start.column))
                .is_some_and(|prefix| prefix.trim().is_empty())
        {
            ranges.push((start.row, end));
        }
    };

    // Rust attributes and Python decorators are siblings of the declaration.
    // Other grammars can attach attributes to the declaration or its modifiers.
    let mut previous = definition.prev_named_sibling();
    while let Some(node) = previous {
        if kinds.contains(&node.kind()) {
            record(node);
        } else if !node.is_extra() {
            break;
        }
        previous = node.prev_named_sibling();
    }
    let mut cursor = definition.walk();
    for child in definition.named_children(&mut cursor) {
        if kinds.contains(&child.kind()) {
            record(child);
        } else if child.kind() == "modifiers" {
            let mut cursor = child.walk();
            for modifier in child.named_children(&mut cursor) {
                if kinds.contains(&modifier.kind()) {
                    record(modifier);
                }
            }
        }
    }
    ranges
}

fn is_cpp_conditional_open(lang: Language, line: &str) -> bool {
    if lang != Language::Cpp {
        return false;
    }
    line.strip_prefix('#')
        .and_then(|directive| {
            directive
                .trim_start()
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
        })
        .is_some_and(|directive| matches!(directive, "if" | "ifdef" | "ifndef"))
}

/// Extract doc comment or docstring from lines immediately above a symbol.
/// Returns up to ~200 chars of cleaned comment text, or None.
///
/// Takes a pre-collected `&[&str]` line slice instead of `&str`+`.lines()`
/// so the caller's `line_slices` (v1.12.0 P4 — built once per file) is
/// reused; the older `let lines: Vec<&str> = content.lines().collect()`
/// inside this fn was an O(line_count) allocation per symbol.
pub(super) fn extract_doc_above(
    lines: &[&str],
    symbol_line: usize,
    lang: Language,
    attributes: &[(usize, usize)],
) -> Option<String> {
    if symbol_line <= 1 {
        return None;
    }
    let mut doc_lines: Vec<&str> = Vec::new();
    let mut idx = symbol_line - 2; // 0-indexed line above symbol

    loop {
        if idx >= lines.len() {
            break;
        }
        let trimmed = lines[idx].trim();

        if let Some(&(start, _)) = attributes
            .iter()
            .find(|&&(start, end)| (start..=end).contains(&idx))
        {
            let Some(before) = start.checked_sub(1) else {
                break;
            };
            idx = before;
            continue;
        }

        if is_attribute_line(lang, trimmed) || is_cpp_conditional_open(lang, trimmed) {
            // Attributes / annotations / decorators sit between the doc
            // comment and the symbol; neither doc text nor a walk stopper.
        } else if let Some(comment) = trimmed
            .strip_prefix("--")
            .filter(|_| matches!(lang, Language::Lua | Language::Sql))
        {
            let comment = comment.trim_start_matches('-').trim();
            if !comment.is_empty() {
                doc_lines.push(comment);
            }
        } else if trimmed.starts_with("///")
            || trimmed.starts_with("//!")
            || trimmed.starts_with("//")
            || (trimmed.starts_with('#') && hash_is_comment(lang))
            || trimmed.starts_with("/**")
            || trimmed.starts_with('*')
            || trimmed.starts_with("\"\"\"")
            || trimmed.starts_with("'''")
        {
            let mut cleaned = trimmed
                .trim_start_matches("///")
                .trim_start_matches("//!")
                .trim_start_matches("//")
                .trim_start_matches("/**")
                .trim_start_matches("*/")
                .trim_start_matches('*')
                .trim_start_matches('#');
            // Only a block-comment line can close with `*/`; a `//` line
            // like `// glob src/**/` keeps its text.
            if trimmed.starts_with("/**") || trimmed.starts_with('*') {
                cleaned = cleaned.trim_end_matches("*/");
            }
            let cleaned = cleaned.trim();
            if !cleaned.is_empty() {
                doc_lines.push(cleaned);
            }
        } else if trimmed.is_empty() {
            // skip blank lines between comment and symbol
        } else {
            break;
        }

        if idx == 0 {
            break;
        }
        idx -= 1;
    }

    doc_lines.reverse();
    finish_doc(doc_lines.join(" "))
}

fn finish_doc(mut doc: String) -> Option<String> {
    if doc.is_empty() {
        return None;
    }
    if doc.len() > 200 {
        let mut cut = 200;
        while cut > 0 && !doc.is_char_boundary(cut) {
            cut -= 1;
        }
        doc.truncate(cut);
    }
    Some(doc)
}

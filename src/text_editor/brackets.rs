//! 括号分析：以 Tree-sitter 语法树为准收集括号、标签和 YAML 块层级。
//!
//! 输出按 UTF-8 byte offset 排序，区间互不重叠。字符串、注释和正则里的
//! 括号由语法节点判定后跳过，不做纯文本扫描。
use gpui_kit::HighlightStyle;
use std::{ops::Range, rc::Rc};

/// 一个参与 Rainbow 着色的区间及其嵌套层数和可选的配对区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BracketToken {
    pub(super) range: Range<usize>,
    pub(super) depth: usize,
    /// 同一文件版本里对应括号或标签的区间。自闭合标签和 YAML 块没有配对。
    pub(super) pair: Option<Range<usize>>,
}

/// 与文本版本绑定的括号索引。`text_len` 用来丢弃异步解析前的旧偏移。
#[derive(Debug, Default)]
pub(super) struct BracketIndex {
    text_len: usize,
    tokens: Vec<BracketToken>,
}

impl BracketIndex {
    pub(super) fn clear(&mut self) {
        self.text_len = 0;
        self.tokens.clear();
    }

    pub(super) fn token_count(&self) -> usize {
        self.tokens.len()
    }

    /// 返回与 `range` 相交、且版本仍匹配当前文本的 token。
    pub(super) fn tokens_in(&self, text_len: usize, range: &Range<usize>) -> &[BracketToken] {
        if self.text_len != text_len || range.is_empty() {
            return &[];
        }
        let start = self.tokens.partition_point(|token| token.range.end <= range.start);
        let end = self.tokens.partition_point(|token| token.range.start < range.end);
        &self.tokens[start.min(end)..end]
    }

    /// 光标紧邻或落在某个括号上时，返回它与配对括号的区间。
    pub(super) fn matching_ranges(&self, text_len: usize, cursor: usize) -> Vec<Range<usize>> {
        if self.text_len != text_len {
            return Vec::new();
        }
        let index = self.tokens.partition_point(|token| token.range.end < cursor);
        let Some(token) = self.tokens.get(index) else {
            return Vec::new();
        };
        if token.range.start > cursor {
            return Vec::new();
        }
        token
            .pair
            .clone()
            .map(|pair| vec![token.range.clone(), pair])
            .unwrap_or_default()
    }
}

/// 把 Rainbow 颜色叠加到基础语法样式上，并保持区间完整覆盖。
pub(super) fn overlay_styles(
    range: &Range<usize>,
    base: Vec<(Range<usize>, HighlightStyle)>,
    overrides: &[(Range<usize>, HighlightStyle)],
) -> Vec<(Range<usize>, HighlightStyle)> {
    if overrides.is_empty() {
        return base;
    }
    let mut result = Vec::with_capacity(base.len() + overrides.len() * 2);
    let mut overrides = overrides.iter().peekable();
    for (span, base_style) in base {
        let mut start = span.start.max(range.start);
        let span_end = span.end.min(range.end);
        while start < span_end {
            while overrides
                .peek()
                .is_some_and(|(token, _)| token.end <= start)
            {
                overrides.next();
            }
            let Some((token, token_style)) = overrides.peek() else {
                result.push((start..span_end, base_style));
                break;
            };
            if token.start >= span_end {
                result.push((start..span_end, base_style));
                break;
            }
            let token_start = token.start.max(start);
            let token_end = token.end.min(span_end);
            if token_start > start {
                result.push((start..token_start, base_style));
            }
            if token_end > token_start {
                let mut style = base_style;
                if let Some(color) = token_style.color {
                    style.color = Some(color);
                }
                result.push((token_start..token_end, style));
            }
            start = token_end.max(start);
            if start >= token.end {
                overrides.next();
            }
        }
    }
    merge_adjacent(result)
}

fn merge_adjacent(
    styles: Vec<(Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(styles.len());
    for (range, style) in styles {
        if let Some((last, last_style)) = merged.last_mut()
            && last.end == range.start
            && *last_style == style
        {
            last.end = range.end;
            continue;
        }
        merged.push((range, style));
    }
    merged
}

/// 根据语言和语法树生成括号索引。没有语法树的语言不做文本回退，
/// 避免把字符串或注释里的符号误认成结构。
pub(super) fn analyze(
    language: &str,
    tree: Option<&tree_sitter::Tree>,
    text: &str,
) -> BracketIndex {
    let Some(tree) = tree else {
        return BracketIndex::default();
    };
    let mut tokens = Vec::new();
    match language {
        "xml" | "html" => collect_tags(tree.root_node(), text, 0, &mut tokens),
        "yaml" => {
            let mut raw = Vec::new();
            collect_bracket_chars(tree.root_node(), text, &mut raw, is_yaml_opaque);
            tokens.extend(pair_brackets(raw));
            collect_yaml_blocks(tree.root_node(), &mut tokens);
        }
        language if supports_brackets(language) => {
            let mut raw = Vec::new();
            collect_bracket_chars(tree.root_node(), text, &mut raw, is_opaque);
            tokens.extend(pair_brackets(raw));
        }
        _ => {}
    }
    normalize(tokens, text.len())
}

/// 首版覆盖括号语法明确的常见语言；Markdown、Diff 等没有可靠的代码括号。
fn supports_brackets(language: &str) -> bool {
    matches!(
        language,
        "rust"
            | "python"
            | "javascript"
            | "jsx"
            | "typescript"
            | "tsx"
            | "json"
            | "c"
            | "cpp"
            | "java"
            | "go"
            | "csharp"
            | "kotlin"
            | "swift"
            | "php"
            | "ruby"
            | "lua"
            | "scala"
            | "elixir"
            | "zig"
            | "sql"
            | "bash"
            | "make"
            | "cmake"
            | "proto"
            | "graphql"
            | "css"
            | "toml"
    )
}

fn normalize(mut tokens: Vec<BracketToken>, text_len: usize) -> BracketIndex {
    tokens.retain(|token| token.range.start < token.range.end && token.range.end <= text_len);
    tokens.sort_by_key(|token| (token.range.start, token.range.end));
    let mut last_end = 0;
    tokens.retain(|token| {
        if token.range.start < last_end {
            return false;
        }
        last_end = token.range.end;
        true
    });
    BracketIndex { text_len, tokens }
}

fn collect_bracket_chars(
    node: tree_sitter::Node,
    text: &str,
    out: &mut Vec<(Range<usize>, char)>,
    opaque: fn(&str) -> bool,
) {
    if opaque(node.kind()) {
        return;
    }
    if node.child_count() == 0 {
        let start = node.start_byte();
        let Some(slice) = text.get(node.byte_range()) else {
            return;
        };
        for (offset, byte) in slice.bytes().enumerate() {
            if matches!(byte, b'(' | b')' | b'[' | b']' | b'{' | b'}') {
                let at = start + offset;
                out.push((at..at + 1, byte as char));
            }
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_bracket_chars(child, text, out, opaque);
    }
}

fn is_opaque(kind: &str) -> bool {
    let kind = kind.to_ascii_lowercase();
    kind.contains("comment")
        || kind.contains("string")
        || kind.contains("char")
        || kind.contains("regex")
        || kind.contains("heredoc")
        || kind == "escape_sequence"
}

fn is_yaml_opaque(kind: &str) -> bool {
    let kind = kind.to_ascii_lowercase();
    kind.contains("comment")
        || kind.contains("scalar")
        || matches!(
            kind.as_str(),
            "alias_name" | "anchor_name" | "tag_handle" | "tag_prefix" | "block_scalar"
        )
}

fn pair_brackets(raw: Vec<(Range<usize>, char)>) -> Vec<BracketToken> {
    let mut tokens: Vec<BracketToken> = raw
        .iter()
        .map(|(range, _)| BracketToken {
            range: range.clone(),
            depth: 0,
            pair: None,
        })
        .collect();
    let mut stack: Vec<(char, usize)> = Vec::new();
    for (index, (range, character)) in raw.iter().enumerate() {
        if is_open(*character) {
            let depth = stack.len();
            tokens[index].depth = depth;
            stack.push((*character, index));
        } else if let Some(position) = stack
            .iter()
            .rposition(|(open, _)| closes(*open, *character))
        {
            let (_, open_index) = stack.remove(position);
            let depth = position;
            tokens[open_index].depth = depth;
            tokens[index].depth = depth;
            tokens[open_index].pair = Some(range.clone());
            tokens[index].pair = Some(tokens[open_index].range.clone());
        } else {
            tokens[index].depth = stack.len();
        }
    }
    tokens
}

fn is_open(character: char) -> bool {
    matches!(character, '(' | '[' | '{')
}

fn closes(open: char, close: char) -> bool {
    matches!((open, close), ('(', ')') | ('[', ']') | ('{', '}'))
}

fn collect_tags(
    node: tree_sitter::Node,
    text: &str,
    depth: usize,
    out: &mut Vec<BracketToken>,
) {
    let is_element = matches!(node.kind(), "element" | "script_element" | "style_element");
    if is_element {
        let mut start = None;
        let mut end = None;
        let mut self_closing = None;
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "STag" | "start_tag" => start = tag_name(child, text),
                "ETag" | "end_tag" => end = tag_name(child, text),
                "EmptyElemTag" | "self_closing_tag" => self_closing = tag_name(child, text),
                _ => {}
            }
        }
        match (start, end) {
            (Some(start), Some(end)) => {
                out.push(BracketToken {
                    range: start.clone(),
                    depth,
                    pair: Some(end.clone()),
                });
                out.push(BracketToken {
                    range: end,
                    depth,
                    pair: Some(start),
                });
            }
            (Some(start), None) => out.push(BracketToken {
                range: start,
                depth,
                pair: None,
            }),
            _ => {}
        }
        if let Some(range) = self_closing {
            out.push(BracketToken {
                range,
                depth,
                pair: None,
            });
        }
    }
    let child_depth = if is_element { depth + 1 } else { depth };
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_tags(child, text, child_depth, out);
    }
}

fn tag_name(tag: tree_sitter::Node, text: &str) -> Option<Range<usize>> {
    let mut cursor = tag.walk();
    tag.named_children(&mut cursor)
        .find(|child| matches!(child.kind(), "Name" | "tag_name"))
        .map(|child| child.byte_range())
        .filter(|range| text.get(range.clone()).is_some_and(|name| !name.is_empty()))
}

fn collect_yaml_blocks(node: tree_sitter::Node, out: &mut Vec<BracketToken>) {
    match node.kind() {
        "block_mapping_pair" => {
            if let Some(key) = node.child_by_field_name("key") {
                out.push(BracketToken {
                    range: key.byte_range(),
                    depth: yaml_depth(node),
                    pair: None,
                });
            }
        }
        "block_sequence_item" => {
            if let Some(value) = node.named_child(0)
                && !yaml_is_structural(value)
            {
                out.push(BracketToken {
                    range: value.byte_range(),
                    depth: yaml_depth(node),
                    pair: None,
                });
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_yaml_blocks(child, out);
    }
}

fn yaml_depth(node: tree_sitter::Node) -> usize {
    let mut depth = 0;
    let mut ancestor = node.parent();
    while let Some(node) = ancestor {
        if matches!(node.kind(), "block_mapping" | "block_sequence") {
            depth += 1;
        }
        ancestor = node.parent();
    }
    depth
}

fn yaml_is_structural(node: tree_sitter::Node) -> bool {
    if matches!(
        node.kind(),
        "block_mapping" | "block_sequence" | "flow_mapping" | "flow_sequence"
    ) {
        return true;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .any(yaml_is_structural)
}

/// 与其他模块共享的括号句柄，解析线程只写当前版本的结果。
pub(super) type SharedBracketIndex = Rc<std::cell::RefCell<BracketIndex>>;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::highlighter::LanguageRegistry;

    fn parse(language: &str, text: &str) -> Option<tree_sitter::Tree> {
        super::super::languages::init();
        let config = LanguageRegistry::singleton().language(language)?;
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(config.language.as_ref()?).ok()?;
        parser.parse(text, None)
    }

    fn analyze_text(language: &str, text: &str) -> BracketIndex {
        let tree = parse(language, text);
        analyze(language, tree.as_ref(), text)
    }

    fn token_texts(text: &str, index: &BracketIndex) -> Vec<String> {
        index
            .tokens
            .iter()
            .map(|token| text[token.range.clone()].to_string())
            .collect()
    }

    #[test]
    fn pairs_code_brackets_and_skips_strings_and_comments() {
        let text = "fn f() { let s = \"([\"; /* ) */ let v = [1]; }";
        let index = analyze_text("rust", text);
        assert_eq!(token_texts(text, &index), ["(", ")", "{", "[", "]", "}"]);
        assert_eq!(index.tokens[2].depth, 0);
        assert_eq!(index.tokens[3].depth, 1);
        assert_eq!(&text[index.tokens[3].pair.clone().unwrap()], "]");
        assert_eq!(&text[index.tokens[4].pair.clone().unwrap()], "[");
    }

    #[test]
    fn reports_unmatched_and_mismatched_brackets_without_panicking() {
        let text = "([)";
        let index = analyze_text("rust", text);
        assert_eq!(token_texts(text, &index), ["(", "[", ")"]);
        assert_eq!(index.tokens[0].pair, Some(2..3));
        assert_eq!(index.tokens[1].pair, None);
        assert_eq!(index.matching_ranges(text.len(), 1), vec![0..1, 2..3]);
        assert!(index.matching_ranges(text.len(), 2).is_empty());
        assert!(index.matching_ranges(text.len() + 1, 0).is_empty());
    }

    #[test]
    fn tracks_unicode_byte_offsets() {
        let text = "让 世界 = (1, [2]);";
        let index = analyze_text("rust", text);
        assert_eq!(token_texts(text, &index), ["(", "[", "]", ")"]);
        let start = text.find('(').unwrap();
        assert_eq!(index.tokens[0].range, start..start + 1);
        assert_eq!(index.matching_ranges(text.len(), start + 1), vec![start..start + 1, text.len() - 2..text.len() - 1]);
    }

    #[test]
    fn pairs_xml_tags_and_ignores_attribute_text() {
        let text = "<root><a x=\"(\"><b/></a><c></c></root>";
        let index = analyze_text("xml", text);
        assert_eq!(
            token_texts(text, &index),
            ["root", "a", "b", "a", "c", "c", "root"]
        );
        assert_eq!(index.tokens[0].pair, Some(index.tokens[6].range.clone()));
        assert_eq!(index.tokens[1].pair, Some(index.tokens[3].range.clone()));
        assert_eq!(index.tokens[2].pair, None);
        assert_eq!(index.tokens[2].depth, 2);
        assert_eq!(index.tokens[4].pair, Some(index.tokens[5].range.clone()));
        assert!(!token_texts(text, &index).contains(&"(".to_string()));
    }

    #[test]
    fn pairs_html_tags_and_keeps_void_tags_unpaired() {
        let text = "<div><img src=\"(\"><span></span></div>";
        let index = analyze_text("html", text);
        assert_eq!(
            token_texts(text, &index),
            ["div", "img", "span", "span", "div"]
        );
        assert_eq!(index.tokens[1].pair, None);
        assert_eq!(index.tokens[2].pair, Some(index.tokens[3].range.clone()));
        assert_eq!(index.tokens[0].pair, Some(index.tokens[4].range.clone()));
    }

    #[test]
    fn colors_yaml_flow_brackets_and_indented_keys() {
        let text = "root:\n  child:\n    - one\n    - {a: [1]}\n";
        let index = analyze_text("yaml", text);
        assert_eq!(token_texts(text, &index), ["root", "child", "one", "{", "[", "]", "}"]);
        assert_eq!(index.tokens[0].depth, 1);
        assert_eq!(index.tokens[1].depth, 2);
        assert!(index.tokens.iter().all(|token| {
            let value = &text[token.range.clone()];
            value != ":" && value != "-"
        }));
        assert_eq!(index.tokens[3].pair, Some(index.tokens[6].range.clone()));
    }

    #[test]
    fn colors_json_braces_outside_strings() {
        let text = r#"{"p": {"rename": [{"posn": "p.go:3:8", "message": "renaming \"bar\" to \"baz\""}]}}"#;
        let index = analyze_text("json", text);
        let texts = token_texts(text, &index);
        assert_eq!(texts.iter().filter(|token| *token == "{").count(), 3);
        assert_eq!(texts.iter().filter(|token| *token == "}").count(), 3);
        assert_eq!(texts.iter().filter(|token| *token == "[").count(), 1);
        assert_eq!(texts.iter().filter(|token| *token == "]").count(), 1);
        assert_eq!(index.tokens[0].depth, 0);
    }

    #[test]
    fn overlays_rainbow_colors_without_losing_full_coverage() {
        let base = vec![(0..10, HighlightStyle::default())];
        let color = gpui_kit::rgb(0xff0000).into();
        let overrides = vec![(
            3..4,
            HighlightStyle {
                color: Some(color),
                ..Default::default()
            },
        )];
        let styles = overlay_styles(&(0..10), base, &overrides);
        assert_eq!(
            styles.iter().map(|(range, _)| range.clone()).collect::<Vec<_>>(),
            [0..3, 3..4, 4..10]
        );
        assert_eq!(styles[1].1.color, Some(color));
    }
}

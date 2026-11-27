use gpui::{FontWeight, HighlightStyle, rgb};
use std::ops::Range;

#[derive(Clone, Default)]
pub struct Document {
    pub text: String,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
    pub lines: Vec<Line>,
    pub tables: Vec<Table>,
}

#[derive(Clone)]
pub struct Table {
    pub alignments: Vec<Alignment>,
    pub rows: Vec<Vec<Range<usize>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub range: Range<usize>,
    pub kind: LineKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineKind {
    #[default]
    Text,
    Heading(usize),
    Code,
    Table(usize),
}

struct Builder {
    document: Document,
}

impl Builder {
    fn push(&mut self, text: &str, style: HighlightStyle) {
        let start = self.document.text.len();
        self.document.text.push_str(text);
        if !text.is_empty()
            && (style.font_weight.is_some()
                || style.color.is_some()
                || style.background_color.is_some())
        {
            self.document
                .highlights
                .push((start..self.document.text.len(), style));
        }
    }

    fn plain(&mut self, text: &str) {
        self.push(text, HighlightStyle::default());
    }

    fn flush_paragraph(&mut self, paragraph: &mut String) {
        self.inline(paragraph, false);
        paragraph.clear();
    }

    fn text_line(&mut self, paragraph: &mut String, line: &str) {
        let content = line.trim_end_matches(['\r', '\n']);
        if content.trim().is_empty() || starts_text_block(content) {
            self.flush_paragraph(paragraph);
            self.inline(line, false);
            return;
        }
        if paragraph.is_empty() {
            paragraph.push_str(line);
        } else {
            paragraph.truncate(paragraph.trim_end_matches([' ', '\t', '\r', '\n']).len());
            paragraph.push(' ');
            paragraph.push_str(line.trim_start_matches([' ', '\t']));
        }
        let hard_break = content.ends_with("  ")
            || content
                .bytes()
                .rev()
                .take_while(|&byte| byte == b'\\')
                .count()
                % 2
                == 1;
        if content.len() < line.len() && hard_break {
            self.flush_paragraph(paragraph);
        }
    }

    fn inline(&mut self, mut rest: &str, bold: bool) {
        let mut normal = HighlightStyle::default();
        if bold {
            normal.font_weight = Some(FontWeight::BOLD);
        }
        while !rest.is_empty() {
            if let Some(escaped) = rest.strip_prefix('\\') {
                if let Some(ch) = escaped
                    .chars()
                    .next()
                    .filter(|ch| ch.is_ascii_punctuation())
                {
                    self.push(&ch.to_string(), normal);
                    rest = &escaped[ch.len_utf8()..];
                    continue;
                }
            }
            if rest.starts_with('`') {
                let count = rest.bytes().take_while(|&b| b == b'`').count();
                let delimiter = &rest[..count];
                let body = &rest[count..];
                if let Some((end, _)) = body.match_indices(delimiter).find(|(i, _)| {
                    (*i == 0 || body.as_bytes()[i - 1] != b'`')
                        && body.as_bytes().get(i + count) != Some(&b'`')
                }) {
                    let code = body[..end].replace('\n', " ");
                    let code = if code.starts_with(' ')
                        && code.ends_with(' ')
                        && !code.trim().is_empty()
                    {
                        &code[1..code.len() - 1]
                    } else {
                        &code
                    };
                    let mut style = normal;
                    style.color = Some(rgb(0xb45309).into());
                    style.background_color = Some(rgb(0xe8e8e8).into());
                    self.push(" ", style);
                    self.push(code, style);
                    self.push(" ", style);
                    rest = &body[end + count..];
                    continue;
                }
                self.push(delimiter, normal);
                rest = body;
                continue;
            }
            if let Some(body) = rest.strip_prefix("**") {
                if let Some(end) = body.find("**").filter(|&end| end > 0) {
                    self.inline(&body[..end], true);
                    rest = &body[end + 2..];
                    continue;
                }
            }
            let first = rest.chars().next().unwrap().len_utf8();
            let end = rest[first..]
                .find(['*', '`', '\\'])
                .map_or(rest.len(), |offset| first + offset);
            self.push(&rest[..end], normal);
            rest = &rest[end..];
        }
    }
}

fn cells(line: &str) -> (Vec<String>, bool) {
    let line = line.trim();
    let mut cells = vec![String::new()];
    let mut has_pipe = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'|') => {
                cells.last_mut().unwrap().push(chars.next().unwrap());
            }
            '\\' if chars.peek() == Some(&'\\') => {
                cells.last_mut().unwrap().push_str("\\\\");
                chars.next();
            }
            '|' => {
                has_pipe = true;
                cells.push(String::new());
            }
            _ => cells.last_mut().unwrap().push(ch),
        }
    }
    if line.starts_with('|') {
        cells.remove(0);
    }
    if has_pipe && cells.last().is_some_and(String::is_empty) {
        cells.pop();
    }
    (
        cells
            .into_iter()
            .map(|cell| cell.trim().to_owned())
            .collect(),
        has_pipe,
    )
}

fn alignment(cells: &[String]) -> Option<Vec<Alignment>> {
    if cells.is_empty() {
        return None;
    }
    cells
        .iter()
        .map(|cell| {
            let middle = cell.strip_prefix(':').unwrap_or(cell);
            let middle = middle.strip_suffix(':').unwrap_or(middle);
            if middle.is_empty() || !middle.bytes().all(|b| b == b'-') {
                return None;
            }
            Some(if cell.starts_with(':') && cell.ends_with(':') {
                Alignment::Center
            } else if cell.ends_with(':') {
                Alignment::Right
            } else {
                Alignment::Left
            })
        })
        .collect()
}

fn table(
    builder: &mut Builder,
    rows: &[Vec<String>],
    alignments: Vec<Alignment>,
    line_kinds: &mut Vec<(usize, LineKind)>,
) {
    let kind = LineKind::Table(builder.document.tables.len());
    let mut cell_ranges = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        line_kinds.push((builder.document.text.len(), kind));
        let mut ranges = Vec::with_capacity(alignments.len());
        for col in 0..alignments.len() {
            if col != 0 {
                builder.plain("\t");
            }
            let start = builder.document.text.len();
            builder.inline(row.get(col).map_or("", String::as_str), index == 0);
            ranges.push(start..builder.document.text.len());
        }
        builder.plain("\n");
        cell_ranges.push(ranges);
    }
    builder.document.tables.push(Table {
        alignments,
        rows: cell_ranges,
    });
}

pub fn heading_level(line: &str) -> Option<usize> {
    let line = line.trim_end_matches(['\r', '\n']);
    let spaces = line.len() - line.trim_start_matches(' ').len();
    if spaces > 3 {
        return None;
    }
    let line = &line[spaces..];
    let level = line.bytes().take_while(|&byte| byte == b'#').count();
    ((1..=6).contains(&level)
        && (line.len() == level || matches!(line.as_bytes()[level], b' ' | b'\t')))
    .then_some(level)
}

fn starts_text_block(line: &str) -> bool {
    let line = line.trim_start_matches([' ', '\t']);
    if line.starts_with('>') {
        return true;
    }
    let marker = line.split_ascii_whitespace().next().unwrap_or("");
    matches!(marker, "-" | "+" | "*")
        || marker.strip_suffix(['.', ')']).is_some_and(|digits| {
            (1..=9).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
        || {
            let mut chars = line.bytes().filter(|&byte| !matches!(byte, b' ' | b'\t'));
            chars.next().is_some_and(|rule| {
                matches!(rule, b'-' | b'*' | b'_')
                    && chars.next() == Some(rule)
                    && chars.next() == Some(rule)
                    && chars.all(|byte| byte == rule)
            })
        }
}

pub fn layout(text: &str) -> Document {
    let mut builder = Builder {
        document: Document::default(),
    };
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut fence: Option<(u8, usize)> = None;
    let mut line_kinds = Vec::new();
    let mut paragraph = String::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let marker = trimmed.as_bytes().first().copied().unwrap_or_default();
        let count = trimmed.bytes().take_while(|&byte| byte == marker).count();
        if let Some((opening, length)) = fence {
            if indent <= 3
                && marker == opening
                && count >= length
                && trimmed[count..].trim().is_empty()
            {
                fence = None;
            } else {
                line_kinds.push((builder.document.text.len(), LineKind::Code));
                builder.plain(line);
            }
            continue;
        }
        if indent <= 3
            && matches!(marker, b'`' | b'~')
            && count >= 3
            && (marker != b'`' || !trimmed[count..].contains('`'))
        {
            builder.flush_paragraph(&mut paragraph);
            fence = Some((marker, count));
            continue;
        }
        if let Some(level) = heading_level(line) {
            builder.flush_paragraph(&mut paragraph);
            line_kinds.push((builder.document.text.len(), LineKind::Heading(level)));
            let body = trimmed[level..].trim_start_matches([' ', '\t']);
            let content = body.trim_end_matches(['\r', '\n']);
            let ending = &body[content.len()..];
            let content = content.trim_end_matches([' ', '\t']);
            let without_hashes = content.trim_end_matches('#');
            let content = if without_hashes.is_empty() || without_hashes.ends_with([' ', '\t']) {
                without_hashes.trim_end_matches([' ', '\t'])
            } else {
                content
            };
            builder.inline(content, false);
            builder.plain(ending);
        } else if line.trim().is_empty() {
            builder.text_line(&mut paragraph, line);
        } else if let Some(code) = line.strip_prefix("    ") {
            builder.flush_paragraph(&mut paragraph);
            line_kinds.push((builder.document.text.len(), LineKind::Code));
            builder.plain(code);
        } else if index < lines.len()
            && !lines[index].starts_with("    ")
            && !lines[index].starts_with('\t')
            && (line.contains('|') || lines[index].contains('|'))
        {
            let (header, header_pipe) = cells(line);
            let (delimiter, delimiter_pipe) = cells(lines[index]);
            if (header_pipe || delimiter_pipe)
                && header.len() == delimiter.len()
                && let Some(aligns) = alignment(&delimiter)
            {
                builder.flush_paragraph(&mut paragraph);
                index += 1;
                let mut rows = vec![header];
                while let Some(next) = lines.get(index).copied() {
                    let trimmed = next.trim_start_matches(' ');
                    if next.starts_with("    ")
                        || heading_level(next).is_some()
                        || trimmed.starts_with(['>', '\t'])
                        || trimmed.starts_with("```")
                        || trimmed.starts_with("~~~")
                        || !next.contains('|')
                    {
                        break;
                    }
                    let (row, has_pipe) = cells(next);
                    if !has_pipe {
                        break;
                    }
                    rows.push(row);
                    index += 1;
                }
                table(&mut builder, &rows, aligns, &mut line_kinds);
            } else {
                builder.text_line(&mut paragraph, line);
            }
        } else {
            builder.text_line(&mut paragraph, line);
        }
    }
    builder.flush_paragraph(&mut paragraph);
    let mut offset = 0;
    let mut kinds = line_kinds.into_iter().peekable();
    builder.document.lines = builder
        .document
        .text
        .split_inclusive('\n')
        .map(|text| {
            let content = text
                .strip_suffix('\n')
                .map_or(text, |line| line.strip_suffix('\r').unwrap_or(line));
            let line = Line {
                range: offset..offset + content.len(),
                kind: kinds
                    .next_if(|(start, _)| *start == offset)
                    .map_or(LineKind::Text, |(_, kind)| kind),
            };
            offset += text.len();
            line
        })
        .collect();
    builder.document
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headings_and_code() {
        let document = layout("# Title\r\n```md\n# code\n\n```\n    indented\nplain");
        assert_eq!(document.text, "Title\r\n# code\n\nindented\nplain");
        let lines: Vec<_> = document
            .lines
            .iter()
            .map(|line| (&document.text[line.range.clone()], line.kind))
            .collect();
        assert_eq!(
            lines,
            vec![
                ("Title", LineKind::Heading(1)),
                ("# code", LineKind::Code),
                ("", LineKind::Code),
                ("indented", LineKind::Code),
                ("plain", LineKind::Text),
            ]
        );
    }
    #[test]
    fn tables() {
        let document = layout("| A | B | C |\n| :--- | :---: | ---: |\n| 猫 | 🙂 | 42 |\n");
        assert_eq!(document.text, "A\tB\tC\n猫\t🙂\t42\n");
        let table = &document.tables[0];
        assert_eq!(
            table.alignments,
            [Alignment::Left, Alignment::Center, Alignment::Right]
        );
        let body: Vec<_> = table.rows[1]
            .iter()
            .map(|range| &document.text[range.clone()])
            .collect();
        assert_eq!(body, ["猫", "🙂", "42"]);
    }
    #[test]
    fn table_rows_keep_empty_columns_and_escaped_pipes() {
        assert_eq!(
            cells("|| B ||"),
            (vec![String::new(), "B".to_owned(), String::new()], true)
        );
        let document = layout(
            "| **A** | B |\n| - | -: |\n| `x\\|y` |\n| z | 42 | ignored |\n# After | table\n",
        );
        assert!(!document.text.contains("**"));
        assert_eq!(document.text, "A\tB\n x|y \t\nz\t42\nAfter | table\n");
        assert!(document.tables[0].rows[1][1].is_empty());
        assert!(
            document.lines[..3]
                .iter()
                .all(|line| line.kind == LineKind::Table(0))
        );
        assert_eq!(document.lines[3].kind, LineKind::Heading(1));
    }

    #[test]
    fn single_column_tables_do_not_consume_indented_code() {
        let document = layout("| Header |\n---\n| value |\n    | code |\n");
        assert_eq!(document.lines[0].kind, LineKind::Table(0));
        assert_eq!(document.lines.last().unwrap().kind, LineKind::Code);
    }

    #[test]
    fn separate_tables_have_distinct_ids() {
        let document = layout("| First |\n| --- |\n\n| Second |\n| --- |\n| value |\n");
        let kinds: Vec<_> = document.lines.iter().map(|line| line.kind).collect();
        assert_eq!(
            kinds,
            [
                LineKind::Table(0),
                LineKind::Text,
                LineKind::Table(1),
                LineKind::Table(1)
            ]
        );
        assert_eq!(document.tables[0].rows.len(), 1);
        assert_eq!(document.tables[1].rows.len(), 2);
    }

    #[test]
    fn joins_prose_and_preserves_blank_lines_and_blocks() {
        let document = layout(concat!(
            "First **bold\r\n  continuation**\r\n    \r\nNext\nparagraph\n",
            "# Title\nMore\ntext\n```\ncode\ncode\n```\n- item\n- item\nLast",
        ));
        assert_eq!(
            document.text,
            "First bold continuation\r\n    \r\nNext paragraph\nTitle\nMore text\ncode\ncode\n- item\n- item\nLast"
        );
        assert_eq!(document.highlights.len(), 1);
        assert_eq!(
            &document.text[document.highlights[0].0.clone()],
            "bold continuation"
        );
        assert_eq!(document.lines[3].kind, LineKind::Heading(1));
        assert_eq!(document.lines[5].kind, LineKind::Code);
        assert_eq!(document.lines[6].kind, LineKind::Code);
    }

    #[test]
    fn preserves_hard_breaks() {
        assert_eq!(
            layout("First\ncontinued  \nNext\\\nLast").text,
            "First continued  \nNext\\\nLast"
        );
    }

    #[test]
    fn inline_formatting() {
        assert_eq!(layout("**bold** `code` \\*\n").text, "bold  code  *\n");
    }
}

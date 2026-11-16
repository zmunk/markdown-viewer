use eframe::egui;
use unicode_width::UnicodeWidthStr;

const BOLD: &str = "markdown-bold";

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // Keep a usable fallback on machines without system fonts.
    fonts.families.insert(
        egui::FontFamily::Name(BOLD.into()),
        fonts.families[&egui::FontFamily::Monospace].clone(),
    );
    let mut database = fontdb::Database::new();
    database.load_system_fonts();
    let query = fontdb::Query {
        families: &[fontdb::Family::Monospace],
        weight: fontdb::Weight::BOLD,
        ..Default::default()
    };
    if let Some(id) = database.query(&query) {
        if let Some(data) = database.with_face_data(id, |bytes, index| {
            let mut data = egui::FontData::from_owned(bytes.to_vec());
            data.index = index;
            data
        }) {
            fonts.font_data.insert(BOLD.into(), data.into());
            fonts
                .families
                .insert(egui::FontFamily::Name(BOLD.into()), vec![BOLD.into()]);
        }
    }
    ctx.set_fonts(fonts);
}

fn format(font: &egui::FontId, color: egui::Color32, bold: bool, code: bool) -> egui::TextFormat {
    let mut font = font.clone();
    if bold {
        font.family = egui::FontFamily::Name(BOLD.into());
    }
    egui::TextFormat {
        font_id: font,
        color,
        background: if code {
            egui::Color32::from_gray(232)
        } else {
            egui::Color32::TRANSPARENT
        },
        ..Default::default()
    }
}

fn inline(
    job: &mut egui::text::LayoutJob,
    text: &str,
    font: &egui::FontId,
    color: egui::Color32,
    bold: bool,
) {
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(escaped) = rest.strip_prefix('\\') {
            if let Some(ch) = escaped
                .chars()
                .next()
                .filter(|ch| ch.is_ascii_punctuation())
            {
                job.append(&ch.to_string(), 0.0, format(font, color, bold, false));
                rest = &escaped[ch.len_utf8()..];
                continue;
            }
        }
        if rest.starts_with('`') {
            let count = rest.bytes().take_while(|&b| b == b'`').count();
            let delimiter = &rest[..count];
            let body = &rest[count..];
            let closing = body.match_indices(delimiter).find(|(i, _)| {
                (*i == 0 || body.as_bytes()[i - 1] != b'`')
                    && body.as_bytes().get(i + count) != Some(&b'`')
            });
            if let Some((end, _)) = closing {
                let code = body[..end].replace('\n', " ");
                let code =
                    if code.starts_with(' ') && code.ends_with(' ') && !code.trim().is_empty() {
                        &code[1..code.len() - 1]
                    } else {
                        &code
                    };
                job.append(
                    code,
                    0.0,
                    format(font, egui::Color32::from_rgb(0xB4, 0x53, 0x09), bold, true),
                );
                rest = &body[end + count..];
                continue;
            }
            job.append(delimiter, 0.0, format(font, color, bold, false));
            rest = body;
            continue;
        }
        if let Some(body) = rest.strip_prefix("**") {
            if let Some(end) = body.find("**").filter(|&end| end > 0) {
                inline(job, &body[..end], font, color, true);
                rest = &body[end + 2..];
                continue;
            }
        }
        let first = rest.chars().next().unwrap().len_utf8();
        let end = rest[first..]
            .find(['*', '`', '\\'])
            .map_or(rest.len(), |offset| first + offset);
        job.append(&rest[..end], 0.0, format(font, color, bold, false));
        rest = &rest[end..];
    }
}

fn cells(line: &str) -> Vec<String> {
    let line = line.trim().trim_matches('|');
    let mut cells = vec![String::new()];
    let mut ticks = 0;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            cells.last_mut().unwrap().push(chars.next().unwrap());
        } else if ch == '`' {
            let mut count = 1;
            while chars.peek() == Some(&'`') {
                chars.next();
                count += 1;
            }
            if ticks == 0 {
                ticks = count;
            } else if ticks == count {
                ticks = 0;
            }
            cells.last_mut().unwrap().push_str(&"`".repeat(count));
        } else if ch == '|' && ticks == 0 {
            cells.push(String::new());
        } else {
            cells.last_mut().unwrap().push(ch);
        }
    }
    cells
        .into_iter()
        .map(|cell| cell.trim().to_owned())
        .collect()
}

fn alignment(line: &str) -> Option<Vec<egui::Align>> {
    if !line.contains('|') {
        return None;
    }
    cells(line)
        .iter()
        .map(|cell| {
            let middle = cell.trim_matches(':');
            if middle.len() < 3 || !middle.bytes().all(|b| b == b'-') {
                return None;
            }
            Some(if cell.ends_with(':') {
                if cell.starts_with(':') {
                    egui::Align::Center
                } else {
                    egui::Align::Max
                }
            } else {
                egui::Align::Min
            })
        })
        .collect()
}

fn table(
    job: &mut egui::text::LayoutJob,
    rows: &[Vec<String>],
    aligns: &[egui::Align],
    font: &egui::FontId,
    color: egui::Color32,
) {
    let widths: Vec<usize> = (0..aligns.len())
        .map(|column| {
            rows.iter()
                .map(|row| {
                    let mut cell = egui::text::LayoutJob::default();
                    inline(
                        &mut cell,
                        row.get(column).map(String::as_str).unwrap_or(""),
                        font,
                        color,
                        false,
                    );
                    UnicodeWidthStr::width(cell.text.as_str())
                })
                .max()
                .unwrap_or(0)
        })
        .collect();
    let border = |left: char, joint: char, right: char| {
        format!(
            "{left}{}{right}\n",
            widths
                .iter()
                .map(|w| "─".repeat(w + 2))
                .collect::<Vec<_>>()
                .join(&joint.to_string())
        )
    };
    job.append(
        &border('┌', '┬', '┐'),
        0.0,
        format(font, color, false, false),
    );
    for (index, row) in rows.iter().enumerate() {
        job.append("│", 0.0, format(font, color, false, false));
        for (column, width) in widths.iter().enumerate() {
            let mut cell = egui::text::LayoutJob::default();
            inline(
                &mut cell,
                row.get(column).map(String::as_str).unwrap_or(""),
                font,
                color,
                index == 0,
            );
            let padding = width.saturating_sub(UnicodeWidthStr::width(cell.text.as_str()));
            let left = match aligns[column] {
                egui::Align::Min => 0,
                egui::Align::Center => padding / 2,
                egui::Align::Max => padding,
            };
            job.append(
                &" ".repeat(left + 1),
                0.0,
                format(font, color, false, false),
            );
            inline(
                job,
                row.get(column).map(String::as_str).unwrap_or(""),
                font,
                color,
                index == 0,
            );
            job.append(
                &format!("{}│", " ".repeat(padding - left + 1)),
                0.0,
                format(font, color, false, false),
            );
        }
        job.append("\n", 0.0, format(font, color, false, false));
        if index == 0 {
            job.append(
                &border('├', '┼', '┤'),
                0.0,
                format(font, color, false, false),
            );
        }
    }
    job.append(
        &border('└', '┴', '┘'),
        0.0,
        format(font, color, false, false),
    );
}

#[cfg(test)]
pub fn layout(text: &str, font: egui::FontId, color: egui::Color32) -> egui::text::LayoutJob {
    layout_with_code_rows(text, font, color).0
}

pub fn layout_with_code_rows(
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
) -> (egui::text::LayoutJob, Vec<usize>) {
    let mut code_rows = Vec::new();
    let mut rendered_rows = 0;
    let mut counted_bytes = 0;
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut fence: Option<(u8, usize)> = None;
    let mut index = 0;
    while index < lines.len() {
        rendered_rows += job.text[counted_bytes..]
            .bytes()
            .filter(|&byte| byte == b'\n')
            .count();
        counted_bytes = job.text.len();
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
                code_rows.push(rendered_rows);
                job.append(line, 0.0, format(&font, color, false, true));
            }
            continue;
        }
        if indent <= 3
            && matches!(marker, b'`' | b'~')
            && count >= 3
            && (marker != b'`' || !trimmed[count..].contains('`'))
        {
            fence = Some((marker, count));
            continue;
        }
        if line.contains('|') && index < lines.len() {
            if let Some(aligns) = alignment(lines[index]) {
                let header = cells(line);
                if header.len() == aligns.len() {
                    index += 1;
                    let mut rows = vec![header];
                    while index < lines.len()
                        && lines[index].contains('|')
                        && !lines[index].trim().is_empty()
                    {
                        rows.push(cells(lines[index]));
                        index += 1;
                    }
                    table(&mut job, &rows, &aligns, &font, color);
                    continue;
                }
            }
        }
        if let Some(level) = super::heading_level(line) {
            let mut heading_font = font.clone();
            heading_font.size *= [2.0, 1.75, 1.5, 1.3, 1.15, 1.05][level - 1];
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
            inline(&mut job, content, &heading_font, color, false);
            job.append(ending, 0.0, format(&heading_font, color, false, false));
        } else if let Some(code) = line.strip_prefix("    ") {
            code_rows.push(rendered_rows);
            job.append(code, 0.0, format(&font, color, false, true));
        } else {
            inline(&mut job, line, &font, color, false);
        }
    }
    (job, code_rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn render(text: &str) -> egui::text::LayoutJob {
        layout(text, egui::FontId::monospace(14.0), egui::Color32::BLACK)
    }
    #[test]
    fn inline_styles_and_literal_code() {
        let job = render("plain **bold** `**literal**` ``a ` b`` \\*\\*raw\\*\\*");
        assert_eq!(job.text, "plain bold **literal** a ` b **raw**");
        assert!(
            job.sections
                .iter()
                .any(|s| s.format.font_id.family == egui::FontFamily::Name(BOLD.into()))
        );
        assert!(
            job.sections
                .iter()
                .any(|s| s.format.background == egui::Color32::from_gray(232))
        );
        assert_eq!(render("**open `open").text, "**open `open");
    }
    #[test]
    fn block_rows_include_blank_lines_but_not_inline_code() {
        let (job, rows) = layout_with_code_rows(
            "`inline`\n```\nshort\n\nlonger\n```\n    indented\n",
            egui::FontId::monospace(14.0),
            egui::Color32::BLACK,
        );
        assert_eq!(job.text, "inline\nshort\n\nlonger\nindented\n");
        assert_eq!(rows, vec![1, 2, 3, 4]);
    }

    #[test]
    fn fences_hide_markers_and_preserve_contents() {
        let job = render("```rust\n**literal**\n# code\n```\nafter\n");
        assert_eq!(job.text, "**literal**\n# code\nafter\n");
        assert_eq!(render("~~~~\n```\n~~~~\n").text, "```\n");
    }
    #[test]
    fn tables_have_borders_alignment_and_inline_styles() {
        let job = render("| Name | Value |\n| :--- | ---: |\n| **x** | `42` |\n| longer | 7 |\n");
        assert_eq!(
            job.text,
            "┌────────┬───────┐\n│ Name   │ Value │\n├────────┼───────┤\n│ x      │    42 │\n│ longer │     7 │\n└────────┴───────┘\n"
        );
        assert_eq!(cells("| a\\|b | `c|d` |"), vec!["a|b", "`c|d`"]);
        assert_eq!(
            render("a | b\nnot | separator\n").text,
            "a | b\nnot | separator\n"
        );
    }
}
